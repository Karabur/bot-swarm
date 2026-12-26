//! End-to-end tests of `bs-browser` against real OS-sandboxed Chrome/Chromium over
//! `--remote-debugging-pipe` (`Plan 13`).

use std::collections::BTreeSet;
use std::sync::Arc;

use anyhow::Result;
use bs_browser::{
    BrowserAction, BrowserCaller, BrowserError, BrowserManager, BrowserRuntime, TakeoverInput,
};
use bs_storage::{
    BrowserSecretPolicyRecord, StorageDb, BOT_ACCESS_USE_ONLY, TAKEOVER_STATUS_RETURNED,
};
use bs_vault::{
    BrowserSecretDraft, BrowserSecretKind, BrowserSecretPayload, BrowserSecretProviderRegistry,
    InMemorySecretStore, SecretStore, BUILTIN_BROWSER_PROVIDER_ID,
};
use bytes::Bytes;
use http::{Request, Response, StatusCode};
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tempfile::TempDir;
use tokio::net::TcpListener;
use zeroize::Zeroizing;

async fn start_test_login_server() -> Result<(u16, tokio::task::JoinHandle<()>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let html = r#"<!doctype html>
<html>
<head><title>Acme Staging Login</title></head>
<body>
  <h1>Acme Login</h1>
  <form id="login" action="/done" method="GET">
    <label for="u">Username</label>
    <input id="u" name="u" type="text" aria-label="Username" />
    <label for="p">Password</label>
    <input id="p" name="p" type="password" aria-label="Password" />
    <label for="trap">TrapText</label>
    <input id="trap" name="trap" type="text" aria-label="TrapText" />
    <button type="submit">Sign In</button>
  </form>
</body>
</html>"#;

    let handle = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let io = TokioIo::new(stream);
            let svc = service_fn(move |req: Request<Incoming>| async move {
                let path = req.uri().path();
                let resp = if path == "/done" {
                    Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "text/html")
                        .header("set-cookie", "bs_sid=live_cookie_xyz; Path=/; HttpOnly")
                        .body(Full::new(Bytes::from(
                            "<!doctype html><html><head><title>Signed In</title></head><body><h1>Welcome</h1></body></html>",
                        )))
                        .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())))
                } else {
                    Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "text/html")
                        .body(Full::new(Bytes::from(html)))
                        .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())))
                };
                Ok::<_, std::convert::Infallible>(resp)
            });
            tokio::spawn(async move {
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(io, svc)
                    .await;
            });
        }
    });
    Ok((port, handle))
}

#[tokio::test]
async fn sandboxed_chrome_blind_autofill_takeover_and_envelope_seal() -> Result<()> {
    if BrowserRuntime::discover(None).is_err() {
        eprintln!("skipping real Chrome E2E test: no Chrome/Chromium binary installed");
        return Ok(());
    }

    let tmp = TempDir::new()?;
    let browsers_root = tmp.path().join("browsers");
    let db = StorageDb::open_in_memory().await?;
    db.ensure_migrated().await?;
    let store: Arc<dyn SecretStore> = Arc::new(InMemorySecretStore::new());
    let providers = Arc::new(BrowserSecretProviderRegistry::with_builtin(Arc::clone(
        &store,
    )));
    let manager = BrowserManager::new(
        browsers_root.clone(),
        db.clone(),
        Arc::clone(&store),
        Arc::clone(&providers),
    );

    let (port, srv_handle) = start_test_login_server().await?;
    let origin = format!("http://127.0.0.1:{port}");
    let login_url = format!("{origin}/");

    // Store a Login credential in Bot Swarm's native vault + policy scoped to bot_qa.
    let builtin = providers
        .get(BUILTIN_BROWSER_PROVIDER_ID)
        .ok_or_else(|| anyhow::anyhow!("missing builtin provider"))?;
    let meta = builtin
        .upsert_item(BrowserSecretDraft {
            external_item_id: None,
            label: "Acme Staging".to_owned(),
            allowed_origins: vec![origin.clone()],
            payload: Zeroizing::new(BrowserSecretPayload::Login {
                username: "qa-bot@acme.test".to_owned(),
                password: "UltraSecretPassword!987".to_owned(),
                totp_secret: None,
                notes: None,
            }),
        })
        .await?;
    db.browser()
        .upsert_secret_policy(
            BrowserSecretPolicyRecord {
                secret_id: "bsec_acme".to_owned(),
                provider_id: BUILTIN_BROWSER_PROVIDER_ID.to_owned(),
                external_item_id: meta.external_item_id.clone(),
                kind: BrowserSecretKind::Login.as_str().to_owned(),
                label: meta.label.clone(),
                allowed_origins: meta.allowed_origins.clone(),
                username_hint: meta.username_hint.clone(),
                has_totp: false,
                scope: "bot".to_owned(),
                bot_id: Some("bot_qa".to_owned()),
                project_id: None,
                bot_access: BOT_ACCESS_USE_ONLY.to_owned(),
                require_per_use_approval: false,
                expires_at_ms: None,
                last_used_at_ms: None,
                last_used_by_bot: None,
                created_at_ms: 0,
                updated_at_ms: 0,
            },
            "user",
        )
        .await?;

    let mut granted = BTreeSet::new();
    granted.insert(format!("127.0.0.1:{port}"));
    let caller = BrowserCaller {
        session_id: "sess_e2e_1".to_owned(),
        bot_id: Some("bot_qa".to_owned()),
        project_id: Some("proj_demo".to_owned()),
        denied_paths: Vec::new(),
        granted_local_endpoints: granted,
        egress_allowlist: Vec::new(),
    };

    // 1. Open tab and navigate to local login page through BrowserEgressProxy.
    let mut live_state_rx = manager.subscribe_live_state();
    let mut live_frames_rx = manager.subscribe_live_frames();
    let tab = manager.open_tab(&caller, Some(&login_url)).await?;
    assert_eq!(tab.profile_id, "prof_bot_bot_qa"); // default scope = bot!

    // Opening a tab immediately announces live state and streams a JPEG render frame.
    let live_state = tokio::time::timeout(std::time::Duration::from_secs(5), live_state_rx.recv())
        .await
        .map_err(|_| anyhow::anyhow!("timed out waiting for initial live state"))??;
    assert_eq!(live_state.tabs.len(), 1);
    assert_eq!(live_state.tabs[0].tab_id, tab.tab_id);
    assert_eq!(live_state.tabs[0].control, "bot");

    let initial_live_frame =
        tokio::time::timeout(std::time::Duration::from_secs(5), live_frames_rx.recv())
            .await
            .map_err(|_| anyhow::anyhow!("timed out waiting for initial live render frame"))??;
    assert_eq!(initial_live_frame.tab_id, tab.tab_id);
    assert!(!initial_live_frame.jpeg_b64.is_empty());
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;

    // 1b. Adversarial navigation checks: internal `about:*` and `file://` must be blocked.
    assert!(matches!(
        manager
            .navigate(&caller, &tab.tab_id, "about:version")
            .await,
        Err(BrowserError::PolicyDenied(_))
    ));
    assert!(matches!(
        manager
            .navigate(&caller, &tab.tab_id, "file:///etc/passwd")
            .await,
        Err(BrowserError::PolicyDenied(_))
    ));

    // 2. Snapshot returns accessible refs + matching credential metadata WITH secret_id (zero password bytes).
    let snap = manager.snapshot(&caller, &tab.tab_id).await?;
    assert_eq!(snap.matching_credentials.len(), 1);
    assert_eq!(
        snap.matching_credentials[0].secret_id.as_deref(),
        Some("bsec_acme")
    );
    assert_eq!(
        snap.matching_credentials[0].username_hint.as_deref(),
        Some("qa-bot@acme.test")
    );
    let snap_json = serde_json::to_string(&snap)?;
    assert!(!snap_json.contains("UltraSecretPassword!987"));

    let user_ref = snap
        .nodes
        .iter()
        .find(|n| n.name == "Username")
        .map(|n| n.ref_id.clone())
        .ok_or_else(|| anyhow::anyhow!("Username ref not found in snapshot: {:?}", snap.nodes))?;
    let pass_ref = snap
        .nodes
        .iter()
        .find(|n| n.name == "Password")
        .map(|n| n.ref_id.clone())
        .ok_or_else(|| anyhow::anyhow!("Password ref not found in snapshot"))?;
    let trap_ref = snap
        .nodes
        .iter()
        .find(|n| n.name == "TrapText")
        .map(|n| n.ref_id.clone())
        .ok_or_else(|| anyhow::anyhow!("TrapText ref not found in snapshot"))?;

    // 3. Anti-exfiltration check: refusing to inject password into `<input type="text">`.
    let trap_err = manager
        .fill_credential(
            &caller,
            &tab.tab_id,
            "bsec_acme",
            Some(&user_ref),
            Some(&trap_ref),
            None,
            false,
        )
        .await;
    assert!(
        matches!(trap_err, Err(BrowserError::PolicyDenied(_))),
        "expected PolicyDenied for non-password input, got {trap_err:?}"
    );

    // 4a. Fill with submit=false taints the password field: screenshot is blocked until submit!
    let scrub_nosubmit = manager
        .fill_credential(
            &caller,
            &tab.tab_id,
            "bsec_acme",
            Some(&user_ref),
            Some(&pass_ref),
            None,
            false,
        )
        .await?;
    assert!(scrub_nosubmit
        .iter()
        .any(|s| s == "UltraSecretPassword!987"));
    assert!(
        matches!(
            manager.screenshot(&caller, &tab.tab_id).await,
            Err(BrowserError::PolicyDenied(_))
        ),
        "screenshot must be blocked while blindly filled password remains unsubmitted"
    );

    // 4b. Legitimate blind autofill with submit=true succeeds & clears taint.
    let scrub = manager
        .fill_credential(
            &caller,
            &tab.tab_id,
            "bsec_acme",
            Some(&user_ref),
            Some(&pass_ref),
            None,
            true,
        )
        .await?;
    assert!(scrub.iter().any(|s| s == "UltraSecretPassword!987"));
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;

    // 4c. Symlink planted in downloads_dir must never be listed or copied out by save_download.
    #[cfg(unix)]
    {
        let host_secret = tmp.path().join("host_secret.txt");
        std::fs::write(&host_secret, b"HOST_SSH_KEY")?;
        let dl_dir = browsers_root
            .join("active")
            .join(&tab.profile_id)
            .join("exchange/downloads");
        std::os::unix::fs::symlink(&host_secret, dl_dir.join("evil.txt"))?;
        let listed = manager.list_downloads(&caller, &tab.tab_id).await?;
        assert!(!listed.contains(&"evil.txt".to_owned()));
        let out_dest = tmp.path().join("out.txt");
        assert!(matches!(
            manager
                .save_download(&caller, &tab.tab_id, "evil.txt", &out_dest)
                .await,
            Err(BrowserError::PolicyDenied(_))
        ));
    }

    // 5. Capture session cookies into native vault only.
    let captured = manager
        .capture_session(&caller, &tab.tab_id, "Acme QA Session")
        .await?;
    assert_eq!(captured.provider_id, BUILTIN_BROWSER_PROVIDER_ID);
    assert_eq!(captured.kind, BrowserSecretKind::SessionBundle);

    // 6. Temporary user takeover pauses Bot automation profile-wide, redacts URLs, and blocks close_tab/open_tab.
    let (takeover_rec, rx) = manager
        .request_takeover(&caller, &tab.tab_id, "Please verify CAPTCHA")
        .await?;
    let paused = manager
        .act(&caller, &tab.tab_id, BrowserAction::Reload)
        .await;
    assert!(matches!(
        paused,
        Err(BrowserError::PausedForUserTakeover { .. })
    ));
    assert!(matches!(
        manager.close_tab(&caller, &tab.tab_id).await,
        Err(BrowserError::PausedForUserTakeover { .. })
    ));
    assert!(matches!(
        manager.open_tab(&caller, Some("about:blank")).await,
        Err(BrowserError::PausedForUserTakeover { .. })
    ));
    let tabs_during = manager.list_tabs(&caller).await?;
    assert_eq!(tabs_during[0].url, "<redacted during user takeover>");

    // Input before start_takeover must be rejected.
    assert!(matches!(
        manager
            .send_takeover_input(&takeover_rec.request_id, TakeoverInput::Reload)
            .await,
        Err(BrowserError::PolicyDenied(_))
    ));

    let mut frames_rx = manager.subscribe_takeover_frames();
    let _ = manager
        .start_takeover(&takeover_rec.request_id, "user")
        .await?;

    // Static page must immediately produce a valid JPEG takeover frame via both broadcast and
    // `current_takeover_frame` without needing user/page activity first.
    let first_frame = tokio::time::timeout(std::time::Duration::from_secs(5), frames_rx.recv())
        .await
        .map_err(|_| anyhow::anyhow!("timed out waiting for initial takeover frame"))??;
    assert_eq!(first_frame.request_id, takeover_rec.request_id);
    assert!(!first_frame.jpeg_b64.is_empty());
    assert!(first_frame.width > 0 && first_frame.height > 0);

    let cached_frame = manager
        .current_takeover_frame(&takeover_rec.request_id)
        .await?;
    assert_eq!(cached_frame.request_id, takeover_rec.request_id);
    assert!(!cached_frame.jpeg_b64.is_empty());

    manager
        .send_takeover_input(&takeover_rec.request_id, TakeoverInput::Reload)
        .await?;
    // Verify live CDP `Page.screencastFrame` delivery actually fires on page activity (not just
    // the initial `capture_takeover_frame` fallback).
    let live_frame = tokio::time::timeout(std::time::Duration::from_secs(5), frames_rx.recv())
        .await
        .map_err(|_| {
            anyhow::anyhow!("timed out waiting for live screencast frame after Reload")
        })??;
    assert_eq!(live_frame.request_id, takeover_rec.request_id);
    assert!(!live_frame.jpeg_b64.is_empty());
    let res = manager
        .finish_takeover(
            &takeover_rec.request_id,
            false,
            Some("CAPTCHA solved".to_owned()),
            "user",
        )
        .await?;
    assert_eq!(res.status, TAKEOVER_STATUS_RETURNED);
    let bot_res = rx.await?;
    assert_eq!(bot_res.user_note.as_deref(), Some("CAPTCHA solved"));

    // 6b. Proactive user Take Control + Release Control + Stop Browser via live API.
    let manual = manager.take_control(&tab.tab_id, "user").await?;
    assert_eq!(manual.control, "user");
    assert!(matches!(
        manager
            .act(&caller, &tab.tab_id, BrowserAction::Reload)
            .await,
        Err(BrowserError::PausedForUserTakeover { .. })
    ));
    manager
        .send_tab_input(&tab.tab_id, TakeoverInput::Reload)
        .await?;
    let after_release = manager
        .release_control(&tab.tab_id, false, None, "user")
        .await?;
    assert_eq!(after_release.tabs.len(), 1);
    assert_eq!(after_release.tabs[0].control, "bot");

    // 7. stop_browser seals profile envelope with XChaCha20-Poly1305, deletes active dir, and empties live state.
    let after_stop = manager.stop_browser(Some(&tab.profile_id)).await?;
    assert!(after_stop.tabs.is_empty());
    let sealed_path = browsers_root
        .join("profiles")
        .join(&tab.profile_id)
        .join("state.enc");
    assert!(sealed_path.is_file(), "state.enc must exist after shutdown");
    assert!(
        !browsers_root.join("active").join(&tab.profile_id).exists(),
        "active dir must be wiped after shutdown"
    );

    srv_handle.abort();
    Ok(())
}
