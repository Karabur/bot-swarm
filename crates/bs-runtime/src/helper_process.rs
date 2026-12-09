//! Starts a helper shell script that must outlive the app, such as the restart after an update.
//!
//! A child of the app stays in the app's process group on the Dock. When the app exits while
//! such a child runs, macOS keeps the app's Dock tile, grayed out, with "background tasks
//! running". A click on that tile starts the old build again, next to the new one. So the app
//! hands the helper to launchd as a one-shot job in the user's GUI domain. The helper is then
//! not a child of the app, and the old tile goes away when the app exits.

use std::ffi::OsStr;
use std::path::Path;
use std::process::{Command, Stdio};

/// Program that loads and unloads launchd jobs.
const LAUNCHCTL: &str = "/bin/launchctl";

/// Where a helper runs.
#[derive(Debug, Clone, Copy)]
pub enum HelperHost<'a> {
    /// A one-shot launchd job with this label in the user's GUI domain. Its property list is
    /// written to `plist_dir/<label>.plist`. A job with the same label is stopped first.
    Launchd { label: &'a str, plist_dir: &'a Path },
    /// A background child of this process. Tests use it, because they cannot load launchd jobs.
    Child,
}

/// Runs `script` with `/bin/sh -c`, with `name` as `$0` and `args` as `$1`, `$2`, ... It
/// returns when the helper has started; it does not wait for the script.
pub fn spawn_helper(
    script: &str,
    name: &str,
    args: &[&OsStr],
    host: HelperHost<'_>,
) -> std::io::Result<()> {
    match host {
        HelperHost::Launchd { label, plist_dir } => {
            spawn_launchd_job(script, name, args, label, plist_dir)
        }
        HelperHost::Child => spawn_child(script, name, args),
    }
}

fn spawn_child(script: &str, name: &str, args: &[&OsStr]) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;
    // The outer shell exits at once, so this process can reap it.
    let detached = format!("(\n{script}\n) </dev/null >/dev/null 2>&1 &\n");
    let status = Command::new("/bin/sh")
        .arg("-c")
        .arg(detached)
        .arg(name)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "the helper `{name}` ended with {status}"
        )))
    }
}

fn spawn_launchd_job(
    script: &str,
    name: &str,
    args: &[&OsStr],
    label: &str,
    plist_dir: &Path,
) -> std::io::Result<()> {
    let mut program = vec!["/bin/sh", "-c", script, name];
    for arg in args {
        program.push(arg.to_str().ok_or_else(|| {
            std::io::Error::other(format!("an argument of the helper `{name}` is not UTF-8"))
        })?);
    }
    std::fs::create_dir_all(plist_dir)?;
    let plist = plist_dir.join(format!("{label}.plist"));
    std::fs::write(&plist, job_plist(label, &program))?;

    // SAFETY: `getuid` has no preconditions and cannot fail.
    let domain = format!("gui/{}", unsafe { libc::getuid() });
    // A job of an earlier helper with this label is still loaded (it ran once and ended), or
    // still runs. Either way the new helper replaces it.
    let _ = Command::new(LAUNCHCTL)
        .arg("bootout")
        .arg(format!("{domain}/{label}"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let output = Command::new(LAUNCHCTL)
        .arg("bootstrap")
        .arg(&domain)
        .arg(&plist)
        .stdin(Stdio::null())
        .output()?;
    if output.status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "launchctl could not start the helper `{name}` ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )))
    }
}

/// The property list of a job that runs `program` once, when it is loaded.
fn job_plist(label: &str, program: &[&str]) -> String {
    let mut arguments = String::new();
    for arg in program {
        arguments.push_str("    <string>");
        arguments.push_str(&xml_escape(arg));
        arguments.push_str("</string>\n");
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n<dict>\n\
         \x20 <key>Label</key>\n  <string>{}</string>\n\
         \x20 <key>ProgramArguments</key>\n  <array>\n{arguments}  </array>\n\
         \x20 <key>RunAtLoad</key>\n  <true/>\n\
         \x20 <key>KeepAlive</key>\n  <false/>\n\
         \x20 <key>AbandonProcessGroup</key>\n  <true/>\n\
         </dict>\n</plist>\n",
        xml_escape(label)
    )
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_job_runs_the_script_once_with_its_arguments_escaped() {
        let plist = job_plist(
            "dev.botswarm.test",
            &[
                "/bin/sh",
                "-c",
                "a < b && c > \"d\"",
                "name",
                "/x/Bot Swarm.app",
            ],
        );
        assert!(plist.contains("<string>dev.botswarm.test</string>"));
        assert!(plist.contains("<string>a &lt; b &amp;&amp; c &gt; &quot;d&quot;</string>"));
        assert!(plist.contains("<string>/x/Bot Swarm.app</string>"));
        assert!(plist.contains("<key>KeepAlive</key>\n  <false/>"));
        assert!(plist.contains("<key>RunAtLoad</key>\n  <true/>"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn plutil_accepts_the_job() {
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let path = tmp.path().join("job.plist");
        std::fs::write(
            &path,
            job_plist("dev.botswarm.test", &["/bin/sh", "-c", "x & y"]),
        )
        .expect("write");
        let Ok(output) = Command::new("/usr/bin/plutil")
            .arg("-lint")
            .arg(&path)
            .output()
        else {
            eprintln!("skipped: no plutil");
            return;
        };
        assert!(output.status.success(), "{output:?}");
    }

    #[test]
    fn a_child_helper_runs_with_its_arguments() {
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let out = tmp.path().join("out.txt");
        spawn_helper(
            r#"printf '%s|%s' "$0" "$1" > "$2""#,
            "probe",
            &[OsStr::new("hello world"), out.as_os_str()],
            HelperHost::Child,
        )
        .expect("helper");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !out.is_file() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert_eq!(
            std::fs::read_to_string(&out).expect("output"),
            "probe|hello world"
        );
    }
}
