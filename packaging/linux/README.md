# Run bot-swarm-daemon as a systemd service

This folder holds the files to run the headless daemon on a Linux server as a hardened system service:

- `bot-swarm.service`: the systemd unit.
- `bot-swarm.sysusers.conf`: makes the `botswarm` system user.

The daemon runs as its own user. Unix permissions keep it and its agents out of all other accounts. The kernel sandbox (`bwrap` or `nono`) limits each agent further. The unit adds systemd hardening on top.

> **Status.** The unit file was written for this release and is not yet tested on a real systemd host. Check `systemd-analyze verify` and the first agent run (see step 7) before you rely on it.

## Requirements

- Linux with systemd 247 or later (250 or later for [Unseal at boot](#unseal-at-boot-optional)).
- `bubblewrap` (`bwrap`) or `nono` on `PATH`. On Debian and Ubuntu: `sudo apt-get install bubblewrap`.
- Unprivileged user namespaces for `bwrap`. Ubuntu 24.04 blocks them through AppArmor by default. To allow them: `sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0`, and put that line (without `sudo sysctl -w`) in `/etc/sysctl.d/60-bot-swarm.conf`.
- `git`, and the agent CLIs that your Bots use (`claude`, `codex` and others).

## Layout

| Path | What |
| :--- | :--- |
| `/usr/local/bin/bot-swarm-daemon` | The binary. |
| `/var/lib/bot-swarm` | `HOME` of the `botswarm` user. Agent CLIs keep their config and caches here. |
| `/var/lib/bot-swarm/.bot-swarm` | The Bot Swarm home: `state.db`, the vault, Bots, Projects, task worktrees, `run/admin.sock`, backups. |
| `/var/lib/bot-swarm/.local/bin` | Agent CLIs installed for the `botswarm` user. It is first on the service `PATH`. |

Keep the Bot Swarm home *below* `HOME`, not equal to it. Agents may not read the Bot Swarm home, but they must read their own CLI config in `HOME`.

## Install

1. Get the binary. Download `bot-swarm-daemon-<version>-linux-x86_64.tar.gz` from the GitHub release and unpack it, or build it:

   ```sh
   cargo build --release --locked -p bs-headless
   ```

2. Install the binary:

   ```sh
   sudo install -m 0755 target/release/bot-swarm-daemon /usr/local/bin/bot-swarm-daemon
   ```

3. Make the user, then install the unit:

   ```sh
   sudo install -m 0644 packaging/linux/bot-swarm.sysusers.conf /usr/lib/sysusers.d/bot-swarm.conf
   sudo systemd-sysusers
   sudo install -m 0644 packaging/linux/bot-swarm.service /etc/systemd/system/bot-swarm.service
   sudo systemctl daemon-reload
   sudo systemd-analyze verify /etc/systemd/system/bot-swarm.service
   ```

   Without `systemd-sysusers`, make the user with `sudo useradd --system --user-group --home-dir /var/lib/bot-swarm --shell /usr/sbin/nologin botswarm`.

4. Make the state folder and the vault. `systemctl start` also makes the folder, but the vault must exist first:

   ```sh
   sudo install -d -m 0700 -o botswarm -g botswarm /var/lib/bot-swarm
   sudo -u botswarm -H bot-swarm-daemon init-vault
   ```

   `init-vault` asks for the passphrase twice. In these commands, `-H` sets `HOME=/var/lib/bot-swarm`, so the default Bot Swarm home is `/var/lib/bot-swarm/.bot-swarm`, the same as in the unit.

5. Start the service:

   ```sh
   sudo systemctl enable --now bot-swarm
   systemctl status bot-swarm
   journalctl -u bot-swarm -f
   ```

6. Unseal the vault after each start, from the server or from a paired admin client:

   ```sh
   sudo -u botswarm -H bot-swarm-daemon unseal
   sudo -u botswarm -H bot-swarm-daemon status
   ```

7. Check that agents can run in the sandbox. Sign in a provider, then start a task from a paired client and watch the log:

   ```sh
   sudo -u botswarm -H bot-swarm-daemon provider --help
   journalctl -u bot-swarm -f
   ```

   If agent runs fail with `kernel sandbox could not be applied`, check the user namespace setting in [Requirements](#requirements).

To pair a phone or another node, see [`apps/bs-headless/README.md`](../../apps/bs-headless/README.md#pair-a-device).

## Change settings

Do not edit the installed unit. Use a drop-in:

```sh
sudo systemctl edit bot-swarm
```

Examples:

```ini
[Service]
# Listen on another address or port. The empty ExecStart= clears the old one.
ExecStart=
ExecStart=/usr/local/bin/bot-swarm-daemon run --home /var/lib/bot-swarm/.bot-swarm --listen 100.64.0.42:9443

# Let the daemon and its agents write to Projects outside /var/lib/bot-swarm.
ReadWritePaths=/srv/repos
```

Without `--listen`, the node accepts no remote connections. You then unseal through the admin socket only (step 6).

## Unseal at boot (optional)

The vault starts locked after each restart. To unseal it without a person, give systemd the passphrase as an encrypted credential. systemd encrypts it with a key of this machine (and the TPM, if there is one), so the file is useless on another machine.

```sh
sudo systemd-creds encrypt --name=bs_vault_key - \
  /var/lib/bot-swarm/.bot-swarm/vault/bs_vault_key.cred
# Type the passphrase, press Enter, then Ctrl-D.
sudo chown botswarm:botswarm /var/lib/bot-swarm/.bot-swarm/vault/bs_vault_key.cred
sudo chmod 0600 /var/lib/bot-swarm/.bot-swarm/vault/bs_vault_key.cred
```

Then add this to a drop-in (`sudo systemctl edit bot-swarm`) and restart:

```ini
[Service]
LoadCredentialEncrypted=bs_vault_key:/var/lib/bot-swarm/.bot-swarm/vault/bs_vault_key.cred
```

This trades security for convenience: anyone who can start the service on this machine gets an unsealed vault.

## What the hardening does

The unit sets:

- `User=botswarm`, `NoNewPrivileges=yes`, `RestrictSUIDSGID=yes`: no root, no privilege gain.
- `ProtectSystem=strict`, `ProtectHome=yes`, `PrivateTmp=yes`, `PrivateDevices=yes`, `StateDirectory=bot-swarm`, `UMask=0077`: the whole file system is read-only except `/var/lib/bot-swarm` and a private `/tmp`. `/home` and `/root` are hidden.
- `ProtectKernelModules`, `ProtectControlGroups`, `ProtectClock`, `LockPersonality`, `RestrictRealtime`, `SystemCallArchitectures=native`.
- `RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK`.
- `KillMode=mixed`, `TimeoutStopSec=60`: on stop, the daemon gets `SIGTERM` first and stops its agents. What is left after 60 seconds gets `SIGKILL`.

Some common options are left out on purpose, because they break the `bwrap` sandbox or the agents. The unit file lists them with the reason: `RestrictNamespaces`, `SystemCallFilter=@system-service`, `CapabilityBoundingSet=`, `ProtectKernelTunables`, `ProtectKernelLogs`, `ProtectProc`, `ProtectHostname` and `MemoryDenyWriteExecute`.

Run `systemd-analyze security bot-swarm` to see the exposure score.

## The `install-service` command

`bot-swarm-daemon install-service` writes a simpler unit from the running binary (see [`apps/bs-headless/README.md`](../../apps/bs-headless/README.md)). It supports user units (`--user`) and any home. It keeps the same split as the layout above: the unit sets `HOME` (from `--service-home`, else `$HOME` for `--user`, else the `--run-as` user's home) and refuses a Bot Swarm home that equals or contains that `HOME`. For the `botswarm` user above, pass `--run-as botswarm --home /var/lib/bot-swarm/.bot-swarm`. The unit in this folder is stricter and fixed to the layout above. Use one of the two, not both: both are named `bot-swarm.service`.

## Not done yet

- No `.deb` or `.rpm` package. The release has a `.tar.gz` with the binary and this folder.
- No arm64 Linux binary in the release.
- No log rotation is needed: logs go to the journal.
