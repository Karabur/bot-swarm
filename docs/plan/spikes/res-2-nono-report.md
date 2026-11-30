# Spike Report `RES-2`: `nono` CLI vs Built-in macOS Seatbelt (`sandbox-exec`) Evaluation

- **Date:** 2026-11-29
- **Crate:** `crates/bs-sandbox` (`T2.5`)
- **Evaluated Host:** macOS (Apple Silicon), `nono 0.74.0` (`/opt/homebrew/bin/nono`), `/usr/bin/sandbox-exec`

---

## 1. Summary of Findings

`KernelSandboxRunner` in `crates/bs-sandbox/src/nono_runner.rs` supports **two** kernel-enforced modes:

1. **External `nono` CLI wrapper mode (`nono run ...`)**:
   - Uses capability flags inspected on `nono 0.74.0`:
     - `--silent`, `--no-diagnostics`, `--no-audit`, `--no-rollback`
     - `--allow-cwd` (required in non-interactive mode; omitting it causes `nono: CWD access requires --allow-cwd in non-interactive mode`)
     - `--workdir <canonical_cwd>`
     - `--block-net` when `spec.allow_network == false`
     - `--read` / `--read-file` for `spec.readable_paths`
     - `--allow` / `--allow-file` for `spec.writable_paths`
   - **Caveat observed during spike:** Even with `--no-audit --no-rollback`, `nono 0.74.0` attempts to write session metadata under `~/.local/state/nono/sessions` (`Failed to write config to .../sessions: File exists (os error 17)` when running inside an outer restricted sandbox). Additionally, `nono run` has no arbitrary `--deny <PATH>` flag for custom Bot Swarm paths such as `~/.bot-swarm/packages` or sibling bot directories (it relies on allowlisting + built-in protected paths or `--config <manifest.json>`).

2. **Built-in macOS Seatbelt mode (`/usr/bin/sandbox-exec -p <sbpl>`)**:
   - Satisfies `NFR-U3` with **zero external binary installation** on macOS.
   - Enforces `(deny default)` and explicitly allows only required macOS runtime/toolchain read paths, `spec.readable_paths`, `spec.cwd`, and `file-write*` strictly for canonicalized `spec.writable_paths` + `/private/tmp` + `/dev/null`.
   - Places `(deny file-read* file-read-metadata file-write* (subpath "<canonical_denied>"))` **after** all allow rules so `spec.denied_paths` (`~/.ssh`, `~/.aws`, `~/.gnupg`, `~/.config/gh`, `~/.bot-swarm/packages`, `~/.bot-swarm/vault`, `~/.bot-swarm/state.db`, `~/.bot-swarm/bots`) always win even when an ancestor directory is readable.

---

## 2. Critical macOS Path Canonicalization Requirement

On macOS, `/var`, `/tmp`, and `/etc` are symlinks to `/private/var`, `/private/tmp`, and `/private/etc` (in particular, `tempfile::TempDir` resolves under `/var/folders/...` -> `/private/var/folders/...`). Seatbelt evaluates kernel vnode paths against the canonical `/private/...` target, so **all paths in generated SBPL rules must be canonicalized** (`canonicalize_best_effort`, which resolves existing ancestors even for not-yet-created leaf files).

---

## 3. Nested Sandbox `EPERM` Behavior in Agent / CI Environments

Running `sandbox-exec -p '(version 1)(allow default)' /bin/echo ok` inside an already-sandboxed macOS process (such as Antigravity's outer Seatbelt sandbox) fails with:

```text
sandbox-exec: sandbox_apply: Operation not permitted
```

macOS's kernel Seatbelt implementation (`sandbox_init` / `sandbox_apply`) forbids nesting a second Seatbelt sandbox inside a process that already has a sandbox profile attached. `bs-sandbox` exposes `is_nested_seatbelt_eperm(&SandboxedOutput)` so tests and diagnostics can detect this condition cleanly rather than misreporting an application bug. Production desktop/daemon launches of `bs-desktop` / `bs-headless` outside an outer `sandbox-exec` wrapper do not hit this limitation.

---

## 4. Toolchain Allowances Needed for `git`, `/bin/sh`, and `claude`

Under `(deny default)` on macOS Seatbelt, real CLI tools (`sh`, `git`, `node`, `claude`) require:

- `(allow process-exec)` and `(allow process-fork)`
- `(allow signal (target same-sandbox))` and `(allow process-info* (target same-sandbox))`
- `(allow sysctl-read)` (required by `dyld`, `libSystem`, Rust `std`, and Node/V8)
- `(allow mach-lookup)` and `(allow ipc-posix-shm*)` (required by CoreFoundation, Security framework, DNS/`mDNSResponder`, and `git` credential/TLS libs)
- `(allow file-read-metadata)` (required for `getcwd`, `realpath`, and directory traversal)
- Read-only grants for `/System`, `/usr/lib`, `/usr/share`, `/usr/bin`, `/usr/sbin`, `/bin`, `/sbin`, `/Library/Apple`, `/opt/homebrew`, `/usr/local`, `/private/var/db/dyld`, `/private/var/db/timezone`, `/private/etc`, `/private/var/run`, and `/dev/{null,zero,random,urandom,tty,dtracehelper,fd/*}`
- Write grants strictly limited to `/dev/null`, `/private/tmp`, and canonicalized `spec.writable_paths`
- `(allow network*)` when `spec.allow_network == true` (for `claude` / API calls) and `(deny network*)` when `false`
