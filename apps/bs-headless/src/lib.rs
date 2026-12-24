//! Library exports and integration tests for the UI-less `bot-swarm-daemon` (`T8.2`).

pub mod access_cmd;
pub mod admin;
pub mod browser_cmd;
pub mod cli;
pub mod conn_limits;
pub mod daemon;
pub mod integration_cmd;
pub mod logging;
pub mod mcp_cmd;
pub mod package_cmd;
pub mod provider_cli;
pub mod sandbox_cmd;
pub mod secret_cmd;
pub mod security_cmd;
pub mod selfdev_cmd;
pub mod selfhost_cmd;
pub mod storage_cmd;
pub mod systemd;
pub mod workflow_cmd;

pub use admin::{
    admin_socket_path, bind_admin_uds_listener, dispatch_admin_request, handle_admin_stream,
    query_admin_uds, send_admin_request, AdminRequest, AdminResponse,
};
pub use cli::{
    parse_endpoint_host_port, resolve_home_dir, run_cli, CliPeerRole, HeadlessCli, HeadlessCommand,
    ProviderCommand,
};
pub use daemon::{
    read_offline_status, FederationServices, HeadlessBootOptions, HeadlessNodeRuntime,
    LanDiscoveryMode, NodeStatusReport,
};
pub use logging::{init_headless_logging, LogBackend};
pub use systemd::{
    default_systemd_unit_path, generate_systemd_unit, write_systemd_unit_file, ServiceUnitOptions,
};

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use bs_core::{ChangeSubmissionOutcome, ProposedFileChange};
    use bs_federation::{
        accept_mtls, compute_change_request_payload_sha256, connect_mtls, DeviceIdentity,
        PairedPeerRecord, PeerRole, PeerRpcMessage, SignedApprovalEnvelope,
        FEDERATION_WIRE_VERSION,
    };
    use bs_proto::NodeId;
    use bs_vault::VaultLockState;
    use std::fs;
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;
    use tempfile::TempDir;

    fn seed_bundled_plugin(home_dir: &Path, pkg_id: &str) -> Result<()> {
        let bundled = home_dir.join("packages/bundled").join(pkg_id);
        fs::create_dir_all(&bundled)?;
        fs::write(
            bundled.join("manifest.toml"),
            format!(
                r#"id = "{pkg_id}"
kind = "plugin"
version = "1.0.0"
api_version = 1
entry = "plugin.ts"

[permissions]
net = ["api.example.com"]
"#
            ),
        )?;
        fs::write(
            bundled.join("plugin.ts"),
            "export function greet(name: string): string { return `hi ${name}`; }\n",
        )?;
        fs::write(
            bundled.join("test.ts"),
            "if (1 + 1 !== 2) throw new Error('bad');\n",
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn headless_runtime_unseal_signed_approval_admin_ipc_and_graceful_shutdown() -> Result<()>
    {
        let tmp = TempDir::new()?;
        let passphrase = "headless-master-passphrase-42";

        // 1. Boot runtime, initialize vault, then drop (simulating server reboot).
        let first_node_id = {
            let rt = HeadlessNodeRuntime::boot_with_systemd_cred_dir(tmp.path(), None).await?;
            assert_eq!(rt.vault().lock_state()?, VaultLockState::Uninitialized);
            rt.vault().initialize_with_passphrase(passphrase)?;
            assert_eq!(rt.vault().lock_state()?, VaultLockState::Unlocked);
            rt.identity().peer_id().clone()
        };

        // 2. Reboot runtime: vault MUST start Locked!
        let runtime =
            Arc::new(HeadlessNodeRuntime::boot_with_systemd_cred_dir(tmp.path(), None).await?);
        assert_eq!(runtime.identity().peer_id(), &first_node_id);
        assert_eq!(runtime.vault().lock_state()?, VaultLockState::Locked);

        // 3. Pair a remote AdminClient (MacBook) into the headless node's paired_peers registry.
        let admin_id =
            DeviceIdentity::generate(NodeId::new("client_macbook"), PeerRole::AdminClient)?;
        let now_ms = 1_764_470_000_000;
        runtime
            .peers_registry()
            .upsert_and_cache(&PairedPeerRecord {
                peer_id: admin_id.peer_id().clone(),
                role: PeerRole::AdminClient,
                ed25519_pubkey_hex: admin_id.ed25519_pubkey_hex(),
                cert_sha256_hex: admin_id.cert_sha256_hex().to_owned(),
                last_endpoint: None,
                paired_at_ms: now_ms,
            })
            .await?;

        // Build client-side registry trusting the headless node.
        let client_db = bs_storage::StorageDb::open_in_memory().await?;
        let client_store = bs_federation::PairedPeersStore::new(client_db);
        client_store
            .upsert_peer(&PairedPeerRecord {
                peer_id: runtime.identity().peer_id().clone(),
                role: PeerRole::PeerNode,
                ed25519_pubkey_hex: runtime.identity().ed25519_pubkey_hex(),
                cert_sha256_hex: runtime.identity().cert_sha256_hex().to_owned(),
                last_endpoint: None,
                paired_at_ms: now_ms,
            })
            .await?;
        let client_reg =
            Arc::new(bs_federation::PairedPeersRegistry::load_from_store(client_store).await?);

        // 4. Seed a bundled plugin and queue a ChangeRequest on the headless node.
        seed_bundled_plugin(tmp.path(), "sample-plugin")?;
        let new_code =
            "export function greet(name: string): string { return `headless ${name}`; }\n";
        let sub = runtime
            .approval_gate()
            .submit_change_request(
                None,
                None,
                "sample-plugin",
                &[ProposedFileChange {
                    rel_path: "plugin.ts".to_owned(),
                    new_content: Some(new_code.to_owned()),
                }],
                "Remote signed upgrade",
            )
            .await?;
        let req_id = match sub {
            ChangeSubmissionOutcome::QueuedForApproval { req_id, .. } => req_id,
            other => anyhow::bail!("expected QueuedForApproval, got {other:?}"),
        };
        let req_rec = runtime
            .db()
            .packages()
            .get_change_request(&req_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("missing change request"))?;
        let payload_sha = compute_change_request_payload_sha256(&req_rec)?;

        // 5. Connect AdminClient over mTLS (tokio::io::duplex) -> send VaultUnsealReq + SignedApprovalSubmit!
        let (srv_io, cli_io) = tokio::io::duplex(65536);
        let rt_for_peer = Arc::clone(&runtime);
        let peer_server_task = tokio::spawn(async move {
            let mut srv_conn = accept_mtls(
                srv_io,
                rt_for_peer.identity(),
                Arc::clone(rt_for_peer.peers_registry()),
            )
            .await?;
            rt_for_peer.serve_peer_connection(&mut srv_conn).await
        });

        let mut cli_conn = connect_mtls(
            cli_io,
            &admin_id,
            client_reg,
            Some(runtime.identity().peer_id()),
        )
        .await?;
        let hello = cli_conn
            .negotiate_hello(admin_id.peer_id(), PeerRole::AdminClient)
            .await?;
        assert_eq!(hello.wire_version, FEDERATION_WIRE_VERSION);

        // 5a. Remote VaultUnsealReq transitions headless vault from Locked -> Unlocked!
        cli_conn
            .send(&PeerRpcMessage::VaultUnsealReq {
                passphrase: passphrase.to_owned(),
            })
            .await?;
        let unseal_resp = cli_conn
            .recv()
            .await?
            .ok_or_else(|| anyhow::anyhow!("missing VaultUnsealResp"))?;
        assert_eq!(
            unseal_resp,
            PeerRpcMessage::VaultUnsealResp {
                ok: true,
                lock_state: VaultLockState::Unlocked,
                error: None,
            }
        );
        assert_eq!(runtime.vault().lock_state()?, VaultLockState::Unlocked);

        // 5b. Remote SignedApprovalSubmit verifies Ed25519 signature and applies to packages/local/!
        let now_real_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis() as i64;
        let envelope = SignedApprovalEnvelope::sign_with_identity(
            &admin_id,
            runtime.identity().peer_id().clone(),
            req_id.clone(),
            payload_sha,
            true,
            Some("Approved remotely from desktop".to_owned()),
            now_real_ms,
        );
        cli_conn
            .send(&PeerRpcMessage::SignedApprovalSubmit(envelope))
            .await?;
        let approval_resp = cli_conn
            .recv()
            .await?
            .ok_or_else(|| anyhow::anyhow!("missing SignedApprovalResp"))?;
        assert_eq!(
            approval_resp,
            PeerRpcMessage::SignedApprovalResp {
                req_id,
                accepted: true,
                error: None,
            }
        );
        assert_eq!(
            fs::read_to_string(tmp.path().join("packages/local/sample-plugin/plugin.ts"))?,
            new_code
        );

        drop(cli_conn);
        peer_server_task.await??;

        // 6. Test local admin IPC (Status, Pair banner, Pause/Resume) over tokio::io::duplex.
        let (adm_srv, adm_cli) = tokio::io::duplex(16384);
        let rt_adm = Arc::clone(&runtime);
        let adm_task = tokio::spawn(async move { handle_admin_stream(adm_srv, &rt_adm).await });
        let status_resp = send_admin_request(adm_cli, &AdminRequest::Status).await?;
        adm_task.await??;
        match status_resp {
            AdminResponse::Status(report) => {
                assert_eq!(report.node_id, first_node_id);
                assert_eq!(report.vault_state, VaultLockState::Unlocked);
                assert_eq!(report.paired_peer_count, 1);
                assert!(report.daemon_running);
            }
            other => anyhow::bail!("expected Status, got {other:?}"),
        }

        let (adm_srv2, adm_cli2) = tokio::io::duplex(16384);
        let rt_adm2 = Arc::clone(&runtime);
        let adm_task2 = tokio::spawn(async move { handle_admin_stream(adm_srv2, &rt_adm2).await });
        let pair_resp = send_admin_request(
            adm_cli2,
            &AdminRequest::Pair {
                host: Some("100.64.0.42".to_owned()),
                port: Some(9443),
                role: PeerRole::AdminClient,
            },
        )
        .await?;
        adm_task2.await??;
        match pair_resp {
            AdminResponse::Pair { uri, banner, .. } => {
                assert!(uri.starts_with("bspair://100.64.0.42:9443?fp="));
                assert!(uri.ends_with("&role=admin_client"), "{uri}");
                assert!(banner.contains(&uri));
                assert!(banner.contains('█'), "banner holds a block QR code");
            }
            other => anyhow::bail!("expected Pair, got {other:?}"),
        }

        // 7. Test daemon run loop + graceful shutdown via CancellationToken.
        let rt_run = Arc::clone(&runtime);
        let run_handle = tokio::spawn(async move { rt_run.run_until_shutdown(None, None).await });
        tokio::time::sleep(Duration::from_millis(25)).await;
        runtime.shutdown_token().cancel();
        run_handle.await??;

        Ok(())
    }

    #[tokio::test]
    async fn provider_admin_requests_store_credentials_in_the_vault() -> Result<()> {
        use crate::admin::AdminSecret;
        use bs_vault::SecretStore;
        let tmp = TempDir::new()?;
        let runtime = HeadlessNodeRuntime::boot_with_systemd_cred_dir(tmp.path(), None).await?;
        let token = "sk-ant-oat01-HEADLESStest_0123456789abcdefghijkl";
        let import = AdminRequest::ProviderImport {
            provider: "claude".to_owned(),
            method: "setup_token".to_owned(),
            secret_name: bs_runtime::providers::SECRET_CLAUDE_OAUTH.to_owned(),
            value: AdminSecret(token.to_owned()),
            account: None,
        };
        assert!(!format!("{import:?}").contains(token), "Debug must redact");

        // Uninitialized vault: the credential cannot be stored.
        match dispatch_admin_request(import.clone(), &runtime).await {
            AdminResponse::Error { message } => assert!(message.contains("vault"), "{message}"),
            other => anyhow::bail!("expected an error, got {other:?}"),
        }

        runtime
            .vault()
            .initialize_with_passphrase("provider-test-passphrase")?;
        assert_eq!(
            dispatch_admin_request(import, &runtime).await,
            AdminResponse::ProviderOk
        );
        let AdminResponse::Providers { providers } =
            dispatch_admin_request(AdminRequest::ProviderStatus, &runtime).await
        else {
            anyhow::bail!("expected provider status");
        };
        let claude = providers
            .iter()
            .find(|p| p.provider == bs_runtime::ProviderId::Claude)
            .ok_or_else(|| anyhow::anyhow!("claude"))?;
        assert!(claude.signed_in);
        assert!(!serde_json::to_string(&providers)?.contains(token));
        assert_eq!(
            runtime
                .vault()
                .get_secret(bs_runtime::providers::SECRET_CLAUDE_OAUTH)?
                .as_str(),
            token
        );

        assert_eq!(
            dispatch_admin_request(
                AdminRequest::ProviderLogout {
                    provider: "claude".to_owned()
                },
                &runtime
            )
            .await,
            AdminResponse::ProviderOk
        );
        assert!(runtime
            .vault()
            .get_secret(bs_runtime::providers::SECRET_CLAUDE_OAUTH)
            .is_err());
        match dispatch_admin_request(
            AdminRequest::ProviderLogout {
                provider: "cursor".to_owned(),
            },
            &runtime,
        )
        .await
        {
            AdminResponse::Error { message } => assert!(message.contains("cursor")),
            other => anyhow::bail!("expected an error, got {other:?}"),
        }
        Ok(())
    }

    #[tokio::test]
    async fn bot_secret_admin_requests_store_values_in_the_vault_and_never_return_them(
    ) -> Result<()> {
        use crate::admin::AdminSecret;
        use bs_vault::SecretStore;
        let tmp = TempDir::new()?;
        let runtime = HeadlessNodeRuntime::boot_with_systemd_cred_dir(tmp.path(), None).await?;
        let value = "lin_api_HEADLESS_secret_0123456789";
        let set = |value: Option<&str>| AdminRequest::BotSecretSet {
            name: "linear".to_owned(),
            hosts: vec!["api.linear.app".to_owned()],
            note: String::new(),
            value: value.map(|v| AdminSecret(v.to_owned())),
        };
        assert!(
            !format!("{:?}", set(Some(value))).contains(value),
            "Debug must redact"
        );

        // A sealed (uninitialized) vault cannot store the value.
        match dispatch_admin_request(set(Some(value)), &runtime).await {
            AdminResponse::Error { message } => assert!(message.contains("vault"), "{message}"),
            other => anyhow::bail!("expected an error, got {other:?}"),
        }

        runtime
            .vault()
            .initialize_with_passphrase("secret-test-passphrase")?;
        let AdminResponse::BotSecrets { secrets } =
            dispatch_admin_request(set(Some(value)), &runtime).await
        else {
            anyhow::bail!("expected the saved secret");
        };
        assert_eq!(secrets.len(), 1);
        assert!(secrets[0].stored);
        assert_eq!(runtime.vault().get_secret("bot.linear")?.as_str(), value);

        let AdminResponse::BotSecrets { secrets } =
            dispatch_admin_request(AdminRequest::BotSecretList, &runtime).await
        else {
            anyhow::bail!("expected the list");
        };
        assert_eq!(
            secrets[0].allowed_domains,
            vec!["api.linear.app".to_owned()]
        );
        assert!(!serde_json::to_string(&secrets)?.contains(value));

        assert_eq!(
            dispatch_admin_request(
                AdminRequest::BotSecretDelete {
                    name: "linear".to_owned()
                },
                &runtime
            )
            .await,
            AdminResponse::BotSecretDeleted { existed: true }
        );
        assert!(runtime.vault().get_secret("bot.linear").is_err());
        Ok(())
    }

    #[tokio::test]
    async fn integration_admin_requests_store_secrets_and_start_the_listener() -> Result<()> {
        use crate::admin::AdminSecret;
        use bs_vault::SecretStore;
        let tmp = TempDir::new()?;
        let runtime = HeadlessNodeRuntime::boot_with_systemd_cred_dir(tmp.path(), None).await?;
        let secret = "whsec_headless_0123456789";
        let add = AdminRequest::IntegrationHookAdd {
            connector: "linear".to_owned(),
            hook_id: "issues".to_owned(),
            secret: AdminSecret(secret.to_owned()),
        };
        assert!(!format!("{add:?}").contains(secret), "Debug must redact");

        // A sealed vault cannot store the secret.
        match dispatch_admin_request(add.clone(), &runtime).await {
            AdminResponse::Error { message } => assert!(message.contains("vault"), "{message}"),
            other => anyhow::bail!("expected an error, got {other:?}"),
        }
        runtime
            .vault()
            .initialize_with_passphrase("integration-test-passphrase")?;
        let AdminResponse::Integrations { view } = dispatch_admin_request(add, &runtime).await
        else {
            anyhow::bail!("expected the integrations view");
        };
        assert_eq!(view.settings.webhooks.hooks.len(), 1);
        assert_eq!(
            runtime
                .vault()
                .get_secret("integration.webhook.linear.issues")?
                .as_str(),
            secret
        );

        let port = std::net::TcpListener::bind("127.0.0.1:0")?
            .local_addr()?
            .port();
        let AdminResponse::Integrations { view } = dispatch_admin_request(
            AdminRequest::IntegrationSetWebhooks {
                enabled: Some(true),
                bind: None,
                port: Some(port),
            },
            &runtime,
        )
        .await
        else {
            anyhow::bail!("expected the integrations view");
        };
        assert_eq!(
            view.status.webhook_listening,
            Some(format!("http://127.0.0.1:{port}"))
        );
        assert!(!serde_json::to_string(&view)?.contains(secret));
        assert!(crate::integration_cmd::format_view(&view).contains("/webhooks/linear/issues"));

        let AdminResponse::Integrations { view } = dispatch_admin_request(
            AdminRequest::IntegrationHookRemove {
                connector: "linear".to_owned(),
                hook_id: "issues".to_owned(),
            },
            &runtime,
        )
        .await
        else {
            anyhow::bail!("expected the integrations view");
        };
        assert!(view.settings.webhooks.hooks.is_empty());
        assert!(runtime
            .vault()
            .get_secret("integration.webhook.linear.issues")
            .is_err());
        Ok(())
    }

    /// A second runtime on the same home exits with a clear error instead of taking over
    /// the first one's sockets and sessions (review-3 R8).
    #[tokio::test]
    async fn second_runtime_on_same_home_is_refused() -> Result<()> {
        let tmp = TempDir::new()?;
        let first = HeadlessNodeRuntime::boot_with_systemd_cred_dir(tmp.path(), None).await?;
        let err = HeadlessNodeRuntime::boot_with_systemd_cred_dir(tmp.path(), None)
            .await
            .expect_err("second owner must be refused");
        let message = format!("{err:#}");
        assert!(message.contains("already owns"), "{message}");
        drop(first);
        let _again = HeadlessNodeRuntime::boot_with_systemd_cred_dir(tmp.path(), None).await?;
        Ok(())
    }

    #[tokio::test]
    async fn peer_node_cannot_call_admin_rpcs() -> Result<()> {
        let tmp = TempDir::new()?;
        let passphrase = "headless-master-passphrase-42";
        {
            let rt = HeadlessNodeRuntime::boot_with_systemd_cred_dir(tmp.path(), None).await?;
            rt.vault().initialize_with_passphrase(passphrase)?;
        }
        let runtime = HeadlessNodeRuntime::boot_with_systemd_cred_dir(tmp.path(), None).await?;
        assert_eq!(runtime.vault().lock_state()?, VaultLockState::Locked);

        let worker = DeviceIdentity::generate(NodeId::new("node_worker"), PeerRole::PeerNode)?;
        let worker_rec = PairedPeerRecord {
            peer_id: worker.peer_id().clone(),
            role: PeerRole::PeerNode,
            ed25519_pubkey_hex: worker.ed25519_pubkey_hex(),
            cert_sha256_hex: worker.cert_sha256_hex().to_owned(),
            last_endpoint: None,
            paired_at_ms: 0,
        };
        let now_ms = 1_764_470_000_000;

        let err = runtime
            .handle_peer_rpc_message(
                &worker_rec,
                PeerRpcMessage::VaultUnsealReq {
                    passphrase: passphrase.to_owned(),
                },
                now_ms,
            )
            .await
            .expect_err("a peer node must not unseal the vault");
        assert!(format!("{err:#}").contains("vault_unseal_req"), "{err:#}");
        assert_eq!(runtime.vault().lock_state()?, VaultLockState::Locked);

        runtime
            .handle_peer_rpc_message(
                &worker_rec,
                PeerRpcMessage::NodeSetPausedReq { paused: true },
                now_ms,
            )
            .await
            .expect_err("a peer node must not pause the node");
        assert!(!runtime.is_paused());

        // Read-only federation calls still work for peer nodes.
        let status = runtime
            .handle_peer_rpc_message(&worker_rec, PeerRpcMessage::NodeStatusReq, now_ms)
            .await?;
        assert!(matches!(status, Some(PeerRpcMessage::NodeStatusResp(_))));

        // The same unseal from an admin client succeeds.
        let admin_rec = PairedPeerRecord {
            peer_id: NodeId::new("client_admin"),
            role: PeerRole::AdminClient,
            ..worker_rec
        };
        let resp = runtime
            .handle_peer_rpc_message(
                &admin_rec,
                PeerRpcMessage::VaultUnsealReq {
                    passphrase: passphrase.to_owned(),
                },
                now_ms,
            )
            .await?;
        assert!(matches!(
            resp,
            Some(PeerRpcMessage::VaultUnsealResp { ok: true, .. })
        ));
        Ok(())
    }

    #[tokio::test]
    async fn unpair_removes_the_peer_and_closes_its_live_connection() -> Result<()> {
        let tmp = TempDir::new()?;
        let runtime =
            Arc::new(HeadlessNodeRuntime::boot_with_systemd_cred_dir(tmp.path(), None).await?);
        let admin_id =
            DeviceIdentity::generate(NodeId::new("client_lost_phone"), PeerRole::AdminClient)?;
        let admin_rec = PairedPeerRecord {
            peer_id: admin_id.peer_id().clone(),
            role: PeerRole::AdminClient,
            ed25519_pubkey_hex: admin_id.ed25519_pubkey_hex(),
            cert_sha256_hex: admin_id.cert_sha256_hex().to_owned(),
            last_endpoint: None,
            paired_at_ms: 0,
        };
        runtime
            .peers_registry()
            .upsert_and_cache(&admin_rec)
            .await?;
        let client_reg = Arc::new(bs_federation::PairedPeersRegistry::from_records([
            PairedPeerRecord {
                peer_id: runtime.identity().peer_id().clone(),
                role: PeerRole::PeerNode,
                ed25519_pubkey_hex: runtime.identity().ed25519_pubkey_hex(),
                cert_sha256_hex: runtime.identity().cert_sha256_hex().to_owned(),
                last_endpoint: None,
                paired_at_ms: 0,
            },
        ]));

        let (srv_io, cli_io) = tokio::io::duplex(65536);
        let rt = Arc::clone(&runtime);
        let server = tokio::spawn(async move {
            let mut conn =
                accept_mtls(srv_io, rt.identity(), Arc::clone(rt.peers_registry())).await?;
            rt.serve_peer_connection(&mut conn).await
        });
        let mut cli = connect_mtls(
            cli_io,
            &admin_id,
            Arc::clone(&client_reg),
            Some(runtime.identity().peer_id()),
        )
        .await?;
        cli.negotiate_hello(admin_id.peer_id(), PeerRole::AdminClient)
            .await?;
        cli.send(&PeerRpcMessage::NodeStatusReq).await?;
        assert!(matches!(
            cli.recv().await?,
            Some(PeerRpcMessage::NodeStatusResp(_))
        ));

        // Unpair through the admin socket handler, as `bot-swarm-daemon unpair` does.
        let resp = dispatch_admin_request(
            AdminRequest::Unpair {
                peer_id: "client_lost_phone".to_owned(),
            },
            &runtime,
        )
        .await;
        assert_eq!(
            resp,
            AdminResponse::Unpaired {
                peer_id: "client_lost_phone".to_owned(),
                removed: true,
            }
        );

        // The live connection is closed by the node without any further request.
        tokio::time::timeout(Duration::from_secs(5), server).await???;
        let next = tokio::time::timeout(Duration::from_secs(5), cli.recv()).await?;
        assert!(!matches!(next, Ok(Some(_))), "connection must be closed");

        assert!(runtime.peers_store().list_peers().await?.is_empty());
        assert!(runtime
            .peers_registry()
            .lookup_by_peer_id(admin_id.peer_id())
            .is_none());

        // New connections fail at the TLS handshake.
        let (srv_io, cli_io) = tokio::io::duplex(65536);
        let (srv, cli) = tokio::join!(
            accept_mtls(
                srv_io,
                runtime.identity(),
                Arc::clone(runtime.peers_registry())
            ),
            connect_mtls(
                cli_io,
                &admin_id,
                client_reg,
                Some(runtime.identity().peer_id())
            )
        );
        assert!(srv.is_err());
        assert!(cli.is_err() || srv.is_err());

        // Unpairing again reports that nothing was removed.
        assert!(!runtime.unpair_peer(admin_id.peer_id()).await?);
        Ok(())
    }

    #[tokio::test]
    async fn pair_never_defaults_to_a_loopback_endpoint() -> Result<()> {
        let tmp = TempDir::new()?;
        let runtime = HeadlessNodeRuntime::boot_with_systemd_cred_dir(tmp.path(), None).await?;
        let pair = |host: Option<&str>, port: Option<u16>| AdminRequest::Pair {
            host: host.map(str::to_owned),
            port,
            role: PeerRole::AdminClient,
        };

        // Without a listener there is nothing to advertise.
        let resp = dispatch_admin_request(pair(None, None), &runtime).await;
        match resp {
            AdminResponse::Error { message } => {
                assert!(message.contains("--listen"), "{message}")
            }
            other => anyhow::bail!("expected an error, got {other:?}"),
        }

        // An explicit endpoint is used as given.
        match dispatch_admin_request(pair(Some("100.64.0.42"), Some(7443)), &runtime).await {
            AdminResponse::Pair { uri, endpoint, .. } => {
                assert_eq!(endpoint, "100.64.0.42:7443");
                assert!(uri.starts_with("bspair://100.64.0.42:7443?"));
            }
            other => anyhow::bail!("expected Pair, got {other:?}"),
        }
        Ok(())
    }

    #[tokio::test]
    async fn pair_refuses_to_advertise_a_loopback_listener() -> Result<()> {
        let tmp = TempDir::new()?;
        let runtime =
            Arc::new(HeadlessNodeRuntime::boot_with_systemd_cred_dir(tmp.path(), None).await?);
        let rt = Arc::clone(&runtime);
        let serve =
            tokio::spawn(async move { rt.run_until_shutdown(None, Some("127.0.0.1:0")).await });
        let addr = runtime.wait_for_federation_listen_addr().await?;

        let err = runtime
            .resolve_pairing_endpoint(None, None)
            .expect_err("a loopback listener must not be advertised");
        assert!(format!("{err:#}").contains("--endpoint"), "{err:#}");
        // The listener port is the default when only the host is given.
        assert_eq!(
            runtime.resolve_pairing_endpoint(Some("10.1.2.3".to_owned()), None)?,
            ("10.1.2.3".to_owned(), addr.port())
        );

        runtime.shutdown_token().cancel();
        serve.await??;
        Ok(())
    }

    #[tokio::test]
    async fn browser_admin_requests_manage_providers_secrets_and_profiles_live() -> Result<()> {
        use crate::admin::AdminSecret;
        let tmp = TempDir::new()?;
        let runtime = HeadlessNodeRuntime::boot_with_systemd_cred_dir(tmp.path(), None).await?;
        runtime
            .vault()
            .initialize_with_passphrase("browser-admin-test-passphrase")?;
        assert!(runtime.browser().is_some());
        assert!(runtime.browser_secret_providers().is_some());

        // Builtin provider cannot be disconnected.
        match dispatch_admin_request(
            AdminRequest::BrowserProviderDisconnect {
                provider_id: bs_vault::BUILTIN_BROWSER_PROVIDER_ID.to_owned(),
            },
            &runtime,
        )
        .await
        {
            AdminResponse::Error { message } => {
                assert!(message.contains("cannot be disconnected"), "{message}");
            }
            other => anyhow::bail!("expected error disconnecting builtin, got {other:?}"),
        }

        // Invalid 1Password token prefix is rejected before vault writes.
        match dispatch_admin_request(
            AdminRequest::BrowserProviderConnect1password {
                vault_name: "Bot Swarm".to_owned(),
                read_only: false,
                token: AdminSecret("not_a_service_account_token".to_owned()),
            },
            &runtime,
        )
        .await
        {
            AdminResponse::Error { message } => {
                assert!(message.contains("ops_"), "{message}");
            }
            other => anyhow::bail!("expected error for bad token, got {other:?}"),
        }

        // Deleting a stored native browser secret removes BOTH the SQLite policy and vault payload.
        let builtin = runtime
            .browser_secret_providers()
            .and_then(|r| r.get(bs_vault::BUILTIN_BROWSER_PROVIDER_ID))
            .ok_or_else(|| anyhow::anyhow!("missing builtin provider"))?;
        let meta = builtin
            .upsert_item(bs_vault::BrowserSecretDraft {
                external_item_id: None,
                label: "Headless Login".to_owned(),
                allowed_origins: vec!["https://app.example.com".to_owned()],
                payload: zeroize::Zeroizing::new(bs_vault::BrowserSecretPayload::Login {
                    username: "bot@example.com".to_owned(),
                    password: "StrongTestPassword!99".to_owned(),
                    totp_secret: None,
                    notes: None,
                }),
            })
            .await?;
        runtime
            .db()
            .browser()
            .upsert_secret_policy(
                bs_storage::BrowserSecretPolicyRecord {
                    secret_id: "bsec_headless_1".to_owned(),
                    provider_id: bs_vault::BUILTIN_BROWSER_PROVIDER_ID.to_owned(),
                    external_item_id: meta.external_item_id.clone(),
                    kind: bs_vault::BrowserSecretKind::Login.as_str().to_owned(),
                    label: meta.label,
                    allowed_origins: meta.allowed_origins,
                    username_hint: meta.username_hint,
                    has_totp: false,
                    scope: "global".to_owned(),
                    bot_id: None,
                    project_id: None,
                    bot_access: bs_storage::BOT_ACCESS_USE_ONLY.to_owned(),
                    require_per_use_approval: false,
                    expires_at_ms: None,
                    last_used_at_ms: None,
                    last_used_by_bot: None,
                    created_at_ms: 0,
                    updated_at_ms: 0,
                },
                "test",
            )
            .await?;

        match dispatch_admin_request(
            AdminRequest::BrowserSecretDelete {
                secret_id: "bsec_headless_1".to_owned(),
            },
            &runtime,
        )
        .await
        {
            AdminResponse::BrowserOk { .. } => {}
            other => anyhow::bail!("expected BrowserOk deleting secret, got {other:?}"),
        }
        assert!(builtin.fetch_payload(&meta.external_item_id).await.is_err());
        assert!(runtime
            .db()
            .browser()
            .get_secret_policy("bsec_headless_1")
            .await?
            .is_none());
        Ok(())
    }
}
