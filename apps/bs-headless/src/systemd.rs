//! Hardened `systemd` unit file generator for `bot-swarm-daemon install-service` (`T8.2`, `NFR-S1`).

use anyhow::{Context, Result};
use bs_vault::SYSTEMD_CRED_KEY_NAME;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// What `install-service` puts in the unit.
#[derive(Debug, Clone, Copy)]
pub struct ServiceUnitOptions<'a> {
    /// Binary placed in `ExecStart=`.
    pub bin_path: &'a Path,
    /// The Bot Swarm home (`--home`, `BOT_SWARM_HOME`).
    pub home_dir: &'a Path,
    /// `true` for a `systemctl --user` unit (`WantedBy=default.target`), `false` for a system
    /// unit (`WantedBy=multi-user.target`).
    pub user_mode: bool,
    /// Emit `LoadCredentialEncrypted=bs_vault_key:<home>/vault/bs_vault_key.cred` so
    /// `EncryptedFileVault::open` auto-unseals unattended on boot (`T8.3`).
    pub enable_systemd_creds: bool,
    /// `ExecStart` passes `--listen <addr>` so the service accepts pairing, mobile mTLS
    /// WebSocket, and peer mTLS connections on that port.
    pub listen_addr: Option<&'a str>,
    /// System units only: the daemon and every agent it starts run as that dedicated user
    /// (`User=` / `Group=`). Unix permissions then keep them out of every other account, on top
    /// of the kernel sandbox.
    pub run_as: Option<&'a str>,
    /// `HOME` of the daemon and its agents. Agent CLIs keep their config there (`~/.claude`,
    /// `~/.codex`), so it must stay outside the Bot Swarm home, which agents may not read
    /// (review-3 S-H4). The unit sets it and makes it writable.
    pub service_home: Option<&'a Path>,
}

/// Generates a hardened `bot-swarm.service` `systemd` unit file.
pub fn generate_systemd_unit(opts: &ServiceUnitOptions<'_>) -> String {
    let bin = opts.bin_path.display();
    let home = opts.home_dir.display();
    let wanted_by = if opts.user_mode {
        "default.target"
    } else {
        "multi-user.target"
    };

    let listen_arg = opts
        .listen_addr
        .map(|addr| format!(" --listen {addr}"))
        .unwrap_or_default();

    let run_as_lines = opts
        .run_as
        .filter(|_| !opts.user_mode)
        .map(|user| format!("User={user}\nGroup={user}\n"))
        .unwrap_or_default();

    let cred_line = if opts.enable_systemd_creds {
        format!(
            "LoadCredentialEncrypted={SYSTEMD_CRED_KEY_NAME}:{home}/vault/{SYSTEMD_CRED_KEY_NAME}.cred\n"
        )
    } else {
        String::new()
    };

    let (home_env, rw_paths) = match opts.service_home {
        Some(service_home) => {
            let env = format!("Environment=HOME={}\n", service_home.display());
            let rw = if opts.home_dir.starts_with(service_home) {
                format!("ReadWritePaths={}\n", service_home.display())
            } else {
                format!(
                    "ReadWritePaths={home}\nReadWritePaths={}\n",
                    service_home.display()
                )
            };
            (env, rw)
        }
        None => (String::new(), format!("ReadWritePaths={home}\n")),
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
         {home_env}\
         Environment=BOT_SWARM_HOME={home}\n\
         {cred_line}\
         NoNewPrivileges=true\n\
         PrivateTmp=true\n\
         ProtectSystem=strict\n\
         {rw_paths}\
         UMask=0077\n\
         StandardOutput=journal\n\
         StandardError=journal\n\
         SyslogIdentifier=bot-swarm-daemon\n\
         \n\
         [Install]\n\
         WantedBy={wanted_by}\n"
    )
}

/// Finds `HOME` for the service: `explicit` if given, else `$HOME` for a user unit, else the
/// `--run-as` user's home from the password database, else root's home.
pub fn resolve_service_home(
    explicit: Option<&Path>,
    user_mode: bool,
    run_as: Option<&str>,
) -> Result<PathBuf> {
    if let Some(dir) = explicit {
        return Ok(dir.to_path_buf());
    }
    if user_mode {
        return std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .context("HOME is not set; pass --service-home");
    }
    let account = run_as.unwrap_or("root");
    passwd_home(account).with_context(|| {
        format!("cannot find the home of user `{account}`; create the user first or pass --service-home")
    })
}

/// Refuses a service `HOME` that is the Bot Swarm home or inside it: agent CLIs read their
/// config from `HOME`, and the sandbox denies agents the whole Bot Swarm home (review-3 S-H4).
pub fn check_service_home(service_home: &Path, home_dir: &Path) -> Result<()> {
    let lexical = |p: &Path| -> PathBuf {
        p.components()
            .filter(|c| !matches!(c, Component::CurDir))
            .collect()
    };
    let mut inside = lexical(service_home).starts_with(lexical(home_dir));
    if let (Ok(a), Ok(b)) = (fs::canonicalize(service_home), fs::canonicalize(home_dir)) {
        inside |= a.starts_with(b);
    }
    if inside {
        anyhow::bail!(
            "the service HOME {} is inside the Bot Swarm home {}. Agent CLIs keep their config in \
             HOME, and agents may not read the Bot Swarm home. Put the Bot Swarm home below HOME \
             (for example --home {}/.bot-swarm) or pass another --service-home",
            service_home.display(),
            home_dir.display(),
            service_home.display()
        );
    }
    Ok(())
}

/// The home directory of `user` from the password database (`getpwnam_r`).
pub fn passwd_home(user: &str) -> Option<PathBuf> {
    use std::ffi::{CStr, CString, OsStr};
    use std::os::unix::ffi::OsStrExt;

    let name = CString::new(user).ok()?;
    let mut buf = vec![0 as libc::c_char; 16 * 1024];
    // SAFETY: `passwd` is plain old data; an all-zero value is valid before `getpwnam_r` fills it.
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: every pointer is valid for the call and `buf.len()` is the size of `buf`.
    let rc = unsafe {
        libc::getpwnam_r(
            name.as_ptr(),
            &mut pwd,
            buf.as_mut_ptr(),
            buf.len(),
            &mut result,
        )
    };
    if rc != 0 || result.is_null() || pwd.pw_dir.is_null() {
        return None;
    }
    // SAFETY: on success `pw_dir` points to a NUL-terminated string inside `buf`.
    let dir = unsafe { CStr::from_ptr(pwd.pw_dir) };
    let dir = PathBuf::from(OsStr::from_bytes(dir.to_bytes()));
    (!dir.as_os_str().is_empty()).then_some(dir)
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

/// Checks `opts` and writes the generated `bot-swarm.service` unit file to `output_path`.
pub fn write_systemd_unit_file(
    output_path: &Path,
    opts: &ServiceUnitOptions<'_>,
) -> Result<String> {
    if let Some(user) = opts.run_as {
        validate_run_as_user(user, opts.user_mode)?;
    }
    if let Some(service_home) = opts.service_home {
        check_service_home(service_home, opts.home_dir)?;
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
    let content = generate_systemd_unit(opts);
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

    fn opts<'a>(bin: &'a Path, home: &'a Path) -> ServiceUnitOptions<'a> {
        ServiceUnitOptions {
            bin_path: bin,
            home_dir: home,
            user_mode: true,
            enable_systemd_creds: false,
            listen_addr: None,
            run_as: None,
            service_home: None,
        }
    }

    #[test]
    fn generate_systemd_unit_covers_standard_and_systemd_creds_variants() -> Result<()> {
        let bin = Path::new("/usr/local/bin/bot-swarm-daemon");
        let home = Path::new("/var/lib/bot-swarm");

        let standard_user = generate_systemd_unit(&opts(bin, home));
        assert!(standard_user
            .contains("ExecStart=/usr/local/bin/bot-swarm-daemon run --home /var/lib/bot-swarm"));
        assert!(standard_user.contains("Restart=on-failure"));
        assert!(standard_user.contains("NoNewPrivileges=true"));
        assert!(standard_user.contains("WantedBy=default.target"));
        assert!(!standard_user.contains("LoadCredentialEncrypted="));

        let system_creds = generate_systemd_unit(&ServiceUnitOptions {
            user_mode: false,
            enable_systemd_creds: true,
            listen_addr: Some("0.0.0.0:9443"),
            ..opts(bin, home)
        });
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
        let written = write_systemd_unit_file(
            &out_path,
            &ServiceUnitOptions {
                enable_systemd_creds: true,
                ..opts(bin, home)
            },
        )?;
        assert_eq!(fs::read_to_string(&out_path)?, written);
        Ok(())
    }

    #[test]
    fn a_system_unit_can_run_as_a_dedicated_user() -> Result<()> {
        let bin = Path::new("/usr/local/bin/bot-swarm-daemon");
        let home = Path::new("/var/lib/bot-swarm");
        let system = ServiceUnitOptions {
            user_mode: false,
            ..opts(bin, home)
        };
        let unit = generate_systemd_unit(&ServiceUnitOptions {
            run_as: Some("botswarm"),
            ..system
        });
        assert!(unit.contains("User=botswarm\nGroup=botswarm\n"), "{unit}");
        assert!(!generate_systemd_unit(&system).contains("User="));

        assert!(validate_run_as_user("botswarm", false).is_ok());
        assert!(validate_run_as_user("root", false).is_err());
        assert!(validate_run_as_user("bot swarm", false).is_err());
        assert!(validate_run_as_user("-x", false).is_err());
        assert!(validate_run_as_user("botswarm", true).is_err());
        Ok(())
    }

    #[test]
    fn the_unit_sets_a_writable_home_outside_the_bot_swarm_home() -> Result<()> {
        let bin = Path::new("/usr/local/bin/bot-swarm-daemon");
        let service_home = Path::new("/var/lib/bot-swarm");
        let home = Path::new("/var/lib/bot-swarm/.bot-swarm");
        let unit = generate_systemd_unit(&ServiceUnitOptions {
            user_mode: false,
            run_as: Some("botswarm"),
            service_home: Some(service_home),
            ..opts(bin, home)
        });
        // The same layout as packaging/linux/bot-swarm.service.
        assert!(
            unit.contains("Environment=HOME=/var/lib/bot-swarm\n"),
            "{unit}"
        );
        assert!(unit.contains("Environment=BOT_SWARM_HOME=/var/lib/bot-swarm/.bot-swarm\n"));
        assert!(
            unit.contains("ReadWritePaths=/var/lib/bot-swarm\n"),
            "{unit}"
        );
        assert_eq!(unit.matches("ReadWritePaths=").count(), 1, "{unit}");

        // A HOME elsewhere is writable too, beside the Bot Swarm home.
        let unit = generate_systemd_unit(&ServiceUnitOptions {
            service_home: Some(Path::new("/home/anton")),
            ..opts(bin, Path::new("/srv/bot-swarm"))
        });
        assert!(unit.contains("Environment=HOME=/home/anton\n"), "{unit}");
        assert!(unit.contains("ReadWritePaths=/srv/bot-swarm\nReadWritePaths=/home/anton\n"));
        Ok(())
    }

    #[test]
    fn a_home_inside_the_bot_swarm_home_is_refused() -> Result<()> {
        let bin = Path::new("/usr/local/bin/bot-swarm-daemon");
        let home = Path::new("/var/lib/bot-swarm");
        for bad in [
            "/var/lib/bot-swarm",
            "/var/lib/bot-swarm/",
            "/var/lib/bot-swarm/./u",
        ] {
            let err = check_service_home(Path::new(bad), home)
                .err()
                .with_context(|| format!("{bad} was accepted"))?;
            assert!(err.to_string().contains("--home"), "{err}");
        }
        check_service_home(Path::new("/var/lib"), home)?;
        check_service_home(Path::new("/var/lib/bot-swarm-user"), home)?;

        let tmp = TempDir::new()?;
        let out_path = tmp.path().join("bot-swarm.service");
        let res = write_systemd_unit_file(
            &out_path,
            &ServiceUnitOptions {
                user_mode: false,
                run_as: Some("botswarm"),
                service_home: Some(home),
                ..opts(bin, home)
            },
        );
        assert!(res.is_err());
        assert!(
            !out_path.exists(),
            "no unit is written for a refused layout"
        );

        // Through a symlink, too.
        let real = tmp.path().join("real");
        fs::create_dir_all(real.join("user"))?;
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&real, &link)?;
        assert!(check_service_home(&link.join("user"), &real).is_err());
        Ok(())
    }

    #[test]
    fn service_home_comes_from_the_flag_then_the_account() -> Result<()> {
        assert_eq!(
            resolve_service_home(Some(Path::new("/srv/h")), false, Some("botswarm"))?,
            PathBuf::from("/srv/h")
        );
        // Every Unix host has root in its password database.
        assert!(passwd_home("root").is_some());
        assert_eq!(
            resolve_service_home(None, false, None)?,
            passwd_home("root").context("root")?
        );
        assert!(passwd_home("no-such-user-bs-test").is_none());
        assert!(resolve_service_home(None, false, Some("no-such-user-bs-test")).is_err());
        Ok(())
    }
}
