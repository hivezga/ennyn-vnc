//! Making the server use saved settings, through its systemd user service: what the settings
//! window's Save does. Only a server that runs as the service is started or restarted here;
//! one started by hand, or for another config directory, is left to whoever started it.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};

use crate::control::{self, Reply, Request, Status};
use crate::setup;

const UNIT: &str = "ennyn-vnc.service";

/// How long a server may take to answer after a start or restart.
const START_TIMEOUT: Duration = Duration::from_secs(10);

/// What [`apply`] did to the server.
#[derive(Debug, PartialEq, Eq)]
pub enum Applied {
    /// It was not running; now it runs and starts with the session.
    Started,
    /// The running server already uses everything that was saved.
    Saved,
    Restarted,
    /// A restart would cut off viewers that are connected or waiting for approval, so it is
    /// left to the person.
    WaitingForViewers,
    /// The service is up but its server does not answer, so whether anyone is connected is
    /// not known; restarting is left to the person.
    NotAnswering,
    /// The running server is not the service's, so it has to be restarted by hand.
    NotTheService,
    /// Nothing runs for this config directory, and the service is for the default one.
    NotStarted,
}

/// Makes the server for `dir` use the settings just saved there. `changed` says whether a
/// setting that needs a restart changed, for servers too old to tell; `output` is the newly
/// chosen monitor, when that changed.
pub fn apply(dir: &Path, changed: bool, output: Option<Option<String>>) -> Result<Applied> {
    let ours = crate::unattended::is_default_config(dir);
    let mut status = ask(dir);
    if status.is_none() && ours && is_active() {
        // Still starting, or too busy to answer.
        status = wait_for(dir, |_| true);
        if status.is_none() {
            return Ok(Applied::NotAnswering);
        }
    }
    let Some(status) = status else {
        if !ours {
            return Ok(Applied::NotStarted);
        }
        start(dir)?;
        return Ok(Applied::Started);
    };
    if let Some(name) = output {
        let _ = control::request_timeout(dir, &Request::SetOutput { name }, Duration::from_secs(3));
    }
    if !status.needs_restart.unwrap_or(changed) {
        return Ok(Applied::Saved);
    }
    if !is_the_service(&status) {
        return Ok(Applied::NotTheService);
    }
    if !status.viewers.is_empty() || !status.waiting.is_empty() {
        return Ok(Applied::WaitingForViewers);
    }
    let since = SystemTime::now();
    restart()?;
    wait_until_running(dir, since)?;
    Ok(Applied::Restarted)
}

pub fn restart() -> Result<()> {
    systemctl(&["restart", UNIT])
}

/// Makes the server start with the session and starts it, then waits until it answers. A
/// service that is already installed keeps its unit, which may be edited or the package's.
fn start(dir: &Path) -> Result<()> {
    let since = SystemTime::now();
    let first_time = !check(&["is-enabled", "--quiet", UNIT]);
    if !check(&["cat", UNIT]) || setup::unit_program_is_gone() {
        let exe = server_program().context("ennyn-vnc is not next to ennyn-vnc-tray or on PATH")?;
        setup::install_service(&exe)?;
    } else {
        systemctl(&["enable", UNIT])?;
    }
    // The tray comes back with the session too, unless its entry was removed since.
    if first_time && let Some(tray) = this_program() {
        let _ = setup::install_tray(&tray, false);
    }
    systemctl(&["start", UNIT])?;
    wait_until_running(dir, since)
}

fn systemctl(args: &[&str]) -> Result<()> {
    let st = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .status()
        .context("running systemctl")?;
    if !st.success() {
        bail!("systemctl --user {} failed", args.join(" "));
    }
    Ok(())
}

/// Whether `systemctl --user` answers yes to a question.
fn check(args: &[&str]) -> bool {
    Command::new("systemctl")
        .arg("--user")
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|st| st.success())
}

fn is_active() -> bool {
    check(&["is-active", "--quiet", UNIT])
}

/// Whether the server that sent `status` runs as the service.
fn is_the_service(status: &Status) -> bool {
    match status.pid {
        Some(pid) => {
            std::fs::read_to_string(format!("/proc/{pid}/cgroup")).is_ok_and(|t| in_unit(&t))
        }
        None => is_active(),
    }
}

fn in_unit(cgroup: &str) -> bool {
    cgroup
        .lines()
        .any(|l| l.split('/').any(|part| part == UNIT))
}

fn ask(dir: &Path) -> Option<Status> {
    match control::request(dir, &Request::Status) {
        Ok(Reply::Status(s)) => Some(s),
        _ => None,
    }
}

/// Asks until a server that satisfies `want` answers, or time runs out.
fn wait_for(dir: &Path, want: impl Fn(&Status) -> bool) -> Option<Status> {
    let begun = Instant::now();
    while begun.elapsed() < START_TIMEOUT {
        std::thread::sleep(Duration::from_millis(500));
        if let Some(s) = ask(dir).filter(&want) {
            return Some(s);
        }
    }
    None
}

/// Waits for the service's server to answer; when it does not, says why from its log.
fn wait_until_running(dir: &Path, since: SystemTime) -> Result<()> {
    if wait_for(dir, is_the_service).is_some() {
        return Ok(());
    }
    match logged_error(since) {
        Some(e) => bail!("the server did not start: {e}"),
        None => bail!("the server did not start; see `journalctl --user -u ennyn-vnc`"),
    }
}

/// The error the service's server ended with after `since`. Its output has no priority of
/// its own in the journal, so this looks at the text.
fn logged_error(since: SystemTime) -> Option<String> {
    let since = since.duration_since(UNIX_EPOCH).ok()?.as_secs();
    let out = Command::new("journalctl")
        .args(["--user", "-o", "cat", "--no-pager"])
        .arg(format!("--since=@{since}"))
        .arg(format!("_SYSTEMD_USER_UNIT={UNIT}"))
        .output()
        .ok()?;
    last_error(&String::from_utf8_lossy(&out.stdout))
}

/// The last `Error: ...` line, which is how the server's `main` reports why it ends.
fn last_error(log: &str) -> Option<String> {
    log.lines()
        .rev()
        .find_map(|l| l.strip_prefix("Error: "))
        .map(|e| e.trim().to_string())
}

/// This program's file. After an upgrade replaced it, Linux adds " (deleted)" to the name of
/// the old one; the new one is at the same place.
fn this_program() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    exe.canonicalize().ok().or_else(|| replaced_program(&exe))
}

fn replaced_program(exe: &Path) -> Option<PathBuf> {
    let path = PathBuf::from(exe.to_str()?.strip_suffix(" (deleted)")?);
    path.is_file().then_some(path)
}

/// The `ennyn-vnc` program next to this one, else the one on PATH.
fn server_program() -> Option<PathBuf> {
    this_program()
        .map(|p| p.with_file_name("ennyn-vnc"))
        .filter(|p| p.is_file())
        .or_else(|| find_on_path("ennyn-vnc", &std::env::var_os("PATH")?))
}

fn find_on_path(name: &str, path: &OsStr) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    std::env::split_paths(path)
        .filter(|d| d.is_absolute())
        .map(|d| d.join(name))
        .find(|p| {
            std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_started_by_hand_is_not_the_service() {
        let app = "0::/user.slice/user-1000.slice/user@1000.service/app.slice";
        assert!(in_unit(&format!("{app}/ennyn-vnc.service\n")));
        assert!(in_unit(&format!("{app}/ennyn-vnc.service/child\n")));
        assert!(!in_unit(&format!("{app}/vte-spawn-1.scope\n")));
        assert!(!in_unit(&format!("{app}/not-ennyn-vnc.service\n")));
    }

    #[test]
    fn the_log_gives_the_reason() {
        let log = "Error: an earlier try\n\
                   Error: no usable password yet; run `ennyn-vnc passwd` first\n\n\
                   Caused by:\n    No such file or directory (os error 2)\n";
        assert_eq!(
            last_error(log).unwrap(),
            "no usable password yet; run `ennyn-vnc passwd` first"
        );
        assert_eq!(last_error("INFO sharing\n"), None);
    }

    #[test]
    fn programs_are_found_beside_a_replaced_one_and_on_path() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("ennyn-service-{}", std::process::id()));
        let (empty, bin) = (dir.join("empty"), dir.join("bin"));
        std::fs::create_dir_all(empty.join("ennyn-vnc")).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("ennyn-vnc");
        std::fs::write(&exe, b"").unwrap();
        let path = std::env::join_paths([Path::new("."), &empty, &bin]).unwrap();
        let not_executable = find_on_path("ennyn-vnc", &path);
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let found = find_on_path("ennyn-vnc", &path);
        let replaced = replaced_program(&bin.join("ennyn-vnc (deleted)"));
        let gone = replaced_program(&bin.join("other (deleted)"));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(not_executable, None);
        assert_eq!(found.as_ref(), Some(&exe));
        assert_eq!(replaced.as_ref(), Some(&exe));
        assert_eq!(gone, None);
    }
}
