//! Runs the `ennyn-vnc` binary itself. Uses `--test-pattern`, so no desktop is needed.

use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ennyn_vnc::passwd::PasswordFile;

fn config_dir(tag: &str, ssh_port: u16, rfb_port: u16) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ennyn-cli-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    PasswordFile::create("ana", b"pw")
        .unwrap()
        .save(&dir.join("passwd"))
        .unwrap();
    std::fs::write(
        dir.join("config.toml"),
        format!("rfb_port = {rfb_port}\nssh_listen = \"127.0.0.1:{ssh_port}\"\n"),
    )
    .unwrap();
    dir
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// Waits up to `limit` for the child to exit; kills it and returns None if it does not.
fn exit_within(
    child: &mut std::process::Child,
    limit: Duration,
) -> Option<std::process::ExitStatus> {
    let start = Instant::now();
    while start.elapsed() < limit {
        if let Some(status) = child.try_wait().unwrap() {
            return Some(status);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

fn serve(dir: &PathBuf) -> std::process::Child {
    Command::new(env!("CARGO_BIN_EXE_ennyn-vnc"))
        .args(["--config-dir"])
        .arg(dir)
        .args(["serve", "--test-pattern"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

#[test]
fn exits_with_an_error_when_the_ssh_port_is_taken() {
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let dir = config_dir("ssh", taken.local_addr().unwrap().port(), free_port());
    let mut child = serve(&dir);
    let status = exit_within(&mut child, Duration::from_secs(10));
    let _ = std::fs::remove_dir_all(&dir);
    let status = status.expect("kept running without its SSH listener");
    assert!(!status.success());
}

#[test]
fn exits_with_an_error_when_the_rfb_port_is_taken() {
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let dir = config_dir("rfb", free_port(), taken.local_addr().unwrap().port());
    let mut child = serve(&dir);
    let status = exit_within(&mut child, Duration::from_secs(10));
    let _ = std::fs::remove_dir_all(&dir);
    let status = status.expect("kept running without its RFB listener");
    assert!(!status.success());
}

#[test]
fn keeps_running_when_both_ports_are_free() {
    let dir = config_dir("ok", free_port(), free_port());
    let mut child = serve(&dir);
    let status = exit_within(&mut child, Duration::from_secs(2));
    let _ = std::fs::remove_dir_all(&dir);
    assert!(status.is_none(), "exited early: {status:?}");
}
