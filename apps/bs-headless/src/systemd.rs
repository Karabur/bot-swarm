//! Hardened `systemd` unit file generator for `bot-swarm-daemon install-service` (`T8.2`, `NFR-S1`).

use anyhow::{Context, Result};
use bs_vault::SYSTEMD_CRED_KEY_NAME;
use std::fs;
use std::path::{Path, PathBuf};

/// Generates a hardened `bot-swarm.service` `systemd` unit file.
///
/// - When `user_mode` is `true`, targets `WantedBy=default.target` for `systemctl --user`.
/// - When `user_mode` is `false`, targets `WantedBy=multi-user.target` for system-wide services.
/// - When `enable_systemd_creds` is `true`, emits `LoadCredentialEncrypted=bs_vault_key:<home>/vault/bs_vault_key.cred`
///   so `EncryptedFileVault::open` auto-unseals unattended on boot (`T8.3`).
/// - When `listen_addr` is set, `ExecStart` passes `--listen <addr>` so the service accepts
///   pairing, mobile mTLS WebSocket, and peer mTLS connections on that port.
/// - When `run_as` is set (system units only), the daemon and every agent it starts run as that
///   dedicated user (`User=` / `Group=`): Unix permissions then keep them out of every other
///   account, on top of the kernel sandbox.
pub fn generate_systemd_unit(
    bin_path: &Path,
    home_dir: &Path,
    user_mode: bool,
    enable_systemd_creds: bool,
    listen_addr: Option<&str>,
    run_as: Option<&str>,
) -> String {
    let bin = bin_path.display();
    let home = home_dir.display();
    let wanted_by = if user_mode {
        "default.target"
    } else {
        "multi-user.target"
    };

    let listen_arg = listen_addr
        .map(|addr| format!(" --listen {addr}"))
        .unwrap_or_default();

    let run_as_lines = run_as
        .filter(|_| !user_mode)
        .map(|user| format!("User={user}\nGroup={user}\n"))
        .unwrap_or_default();

    let cred_line = if enable_systemd_creds {
        format!(
            "LoadCredentialEncrypted={SYSTEMD_CRED_KEY_NAME}:{home}/vault/{SYSTEMD_CRED_KEY_NAME}.cred\n"
        )
    } else {
        String::new()
    };

    format!(
        "[Unit]\n\
         Description=Bot Swarm Headless Daemon\n\
         After=network-online.target\n\
         Wants=network-online.target\n\
         \n\
         [Service]\n\
         Type=simple\n\
         {run_as_lines}\
         ExecStart={bin} run --home {home}{listen_arg}\n\
         Restart=on-failure\n\
         RestartSec=5\n\
         Environment=BOT_SWARM_HOME={home}\n\
         {cred_line}\
         NoNewPrivileges=true\n\
         PrivateTmp=true\n\
         ProtectSystem=strict\n\
         ReadWritePaths={home}\n\
         UMask=0077\n\
         StandardOutput=journal\n\
         StandardError=journal\n\
         SyslogIdentifier=bot-swarm-daemon\n\
         \n\
         [Install]\n\
         WantedBy={wanted_by}\n"
    )
}

/// Computes the conventional destination path for `bot-swarm.service`.
pub fn default_systemd_unit_path(home_dir: &Path, user_mode: bool) -> PathBuf {
    if user_mode {
        if let Some(config_home) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(config_home).join("systemd/user/bot-swarm.service");
        }
        if let Some(sys_home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(sys_home).join(".config/systemd/user/bot-swarm.service");
        }
        home_dir.join("systemd/user/bot-swarm.service")
    } else {
        PathBuf::from("/etc/systemd/system/bot-swarm.service")
    }
}

/// Writes the generated `bot-swarm.service` unit file to `output_path`.
pub fn write_systemd_unit_file(
    output_path: &Path,
    bin_path: &Path,
    home_dir: &Path,
    user_mode: bool,
    enable_systemd_creds: bool,
    listen_addr: Option<&str>,
    run_as: Option<&str>,
) -> Result<String> {
    if let Some(user) = run_as {
        validate_run_as_user(user, user_mode)?;
    }
    if let Some(parent) = output_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).with_context(|| {
                format!(
                    "failed to create systemd unit directory {}",
                    parent.display()
                )
            })?;
        }
    }
    let content = generate_systemd_unit(
        bin_path,
        home_dir,
        user_mode,
        enable_systemd_creds,
        listen_addr,
        run_as,
    );
    fs::write(output_path, content.as_bytes())
        .with_context(|| format!("failed to write systemd unit to {}", output_path.display()))?;
    Ok(content)
}

/// Checks the dedicated service user: a plain account name, not `root`, system units only.
pub fn validate_run_as_user(user: &str, user_mode: bool) -> Result<()> {
    if user_mode {
        anyhow::bail!("--run-as needs a system unit; leave out --user");
    }
    let valid = !user.is_empty()
        && user.len() <= 32
        && !user.starts_with('-')
        && user
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    if !valid {
        anyhow::bail!(
            "`{user}` is not a valid account name (lower-case letters, digits, `_`, `-`)"
        );
    }
    if user == "root" {
        anyhow::bail!("the service must not run as root");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn generate_systemd_unit_covers_standard_and_systemd_creds_variants() -> Result<()> {
        let bin = Path::new("/usr/local/bin/bot-swarm-daemon");
        let home = Path::new("/var/lib/bot-swarm");

        let standard_user = generate_systemd_unit(bin, home, true, false, None, None);
        assert!(standard_user
            .contains("ExecStart=/usr/local/bin/bot-swarm-daemon run --home /var/lib/bot-swarm"));
        assert!(standard_user.contains("Restart=on-failure"));
        assert!(standard_user.contains("NoNewPrivileges=true"));
        assert!(standard_user.contains("WantedBy=default.target"));
        assert!(!standard_user.contains("LoadCredentialEncrypted="));

        let system_creds =
            generate_systemd_unit(bin, home, false, true, Some("0.0.0.0:9443"), None);
        assert!(system_creds.contains(
            "LoadCredentialEncrypted=bs_vault_key:/var/lib/bot-swarm/vault/bs_vault_key.cred"
        ));
        assert!(system_creds.contains(
            "ExecStart=/usr/local/bin/bot-swarm-daemon run --home /var/lib/bot-swarm --listen 0.0.0.0:9443\n"
        ));
        assert!(system_creds.contains("WantedBy=multi-user.target"));
        assert!(system_creds.contains("ProtectSystem=strict"));

        let tmp = TempDir::new()?;
        let out_path = tmp.path().join("systemd/bot-swarm.service");
        let written = write_systemd_unit_file(&out_path, bin, home, true, true, None, None)?;
        assert_eq!(fs::read_to_string(&out_path)?, written);
        Ok(())
    }

    #[test]
    fn a_system_unit_can_run_as_a_dedicated_user() -> Result<()> {
        let bin = Path::new("/usr/local/bin/bot-swarm-daemon");
        let home = Path::new("/var/lib/bot-swarm");
        let unit = generate_systemd_unit(bin, home, false, false, None, Some("botswarm"));
        assert!(unit.contains("User=botswarm\nGroup=botswarm\n"), "{unit}");
        assert!(!generate_systemd_unit(bin, home, false, false, None, None).contains("User="));

        assert!(validate_run_as_user("botswarm", false).is_ok());
        assert!(validate_run_as_user("root", false).is_err());
        assert!(validate_run_as_user("bot swarm", false).is_err());
        assert!(validate_run_as_user("-x", false).is_err());
        assert!(validate_run_as_user("botswarm", true).is_err());
        Ok(())
    }
}
