//! End-to-end tests of the SSH listener, driven by the system's `ssh` client: the tunnel
//! carries a full RFB login, and everything else is refused.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use russh::keys::ssh_key::LineEnding;
use russh::keys::{Algorithm, PrivateKey};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, Command};

use crate::passwd::PasswordFile;
use crate::rfb::dh::tests::client_respond;
use crate::rfb::{self, AuthConfig};
use crate::ssh::SshServer;

struct Fixture {
    dir: PathBuf,
    ssh_port: u16,
    rfb_port: u16,
    /// A key listed in authorized_keys, and one that is not.
    good_key: PathBuf,
    other_key: PathBuf,
    _stop: tokio::sync::oneshot::Sender<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn write_key(path: &Path) -> PrivateKey {
    let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
    crate::config::write_private(path, key.to_openssh(LineEnding::LF).unwrap().as_bytes()).unwrap();
    key
}

async fn fixture(tag: &str) -> Fixture {
    let dir = std::env::temp_dir().join(format!("ennyn-tunnel-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let good = write_key(&dir.join("good"));
    write_key(&dir.join("other"));
    let authorized = dir.join("authorized_keys");
    std::fs::write(&authorized, good.public_key().to_openssh().unwrap() + "\n").unwrap();

    let auth = AuthConfig {
        dh: Some(Arc::new(PasswordFile::create("ana", b"tunnel pw").unwrap())),
        srp: None,
    };
    let rfb_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let rfb_port = rfb_listener.local_addr().unwrap().port();
    let ssh_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ssh_port = ssh_listener.local_addr().unwrap().port();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let cfg = Arc::new(rfb::Config::new("tunnel-test", 320, 200, auth));
    tokio::spawn(rfb::serve_on(
        vec![rfb_listener],
        cfg,
        std::future::pending(),
    ));
    let server = SshServer {
        listen: SocketAddr::from(([127, 0, 0, 1], ssh_port)),
        rfb_port,
        host_key: PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap(),
        authorized_keys: authorized,
    };
    tokio::spawn(server.run_on(ssh_listener, async {
        let _ = stopped.await;
    }));
    Fixture {
        good_key: dir.join("good"),
        other_key: dir.join("other"),
        dir,
        ssh_port,
        rfb_port,
        _stop: stop,
    }
}

/// `ssh` with nothing inherited from the user's own configuration, agent or known hosts.
fn ssh(f: &Fixture, key: &Path, extra: &[&str]) -> Command {
    let mut c = Command::new("ssh");
    c.args(["-F", "/dev/null", "-v", "-p"])
        .arg(f.ssh_port.to_string())
        .arg("-i")
        .arg(key)
        .args([
            "-o",
            "IdentitiesOnly=yes",
            "-o",
            "IdentityAgent=none",
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=no",
            "-o",
            "UserKnownHostsFile=/dev/null",
            "-o",
            "ConnectTimeout=10",
        ])
        .args(extra)
        .arg("anyone@127.0.0.1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    c
}

async fn free_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    l.local_addr().unwrap().port()
}

async fn wait_for_port(port: u16) -> Option<TcpStream> {
    for _ in 0..100 {
        if let Ok(s) = TcpStream::connect(("127.0.0.1", port)).await {
            return Some(s);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    None
}

/// Runs to completion and returns (success, stdout, stderr).
async fn finish(c: &mut Command) -> (bool, String, String) {
    let out = tokio::time::timeout(Duration::from_secs(30), c.output())
        .await
        .expect("ssh did not exit")
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

async fn stderr_of(mut child: Child) -> String {
    child.kill().await.unwrap();
    let out = child.wait_with_output().await.unwrap();
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// An RFB login as Screen Sharing does it, over whatever `c` is connected to.
async fn rfb_login(c: &mut TcpStream) -> u32 {
    let mut hello = [0u8; 12];
    c.read_exact(&mut hello).await.unwrap();
    assert_eq!(&hello, b"RFB 003.889\n");
    c.write_all(b"RFB 003.889\n").await.unwrap();
    let mut offer = [0u8; 2];
    c.read_exact(&mut offer).await.unwrap();
    assert_eq!(offer, [1, 30]);
    c.write_u8(30).await.unwrap();
    let g = c.read_u16().await.unwrap();
    let len = c.read_u16().await.unwrap() as usize;
    let (mut p, mut y) = (vec![0u8; len], vec![0u8; len]);
    c.read_exact(&mut p).await.unwrap();
    c.read_exact(&mut y).await.unwrap();
    let (msg, _) = client_respond(g, &p, &y, "ana", "tunnel pw");
    c.write_all(&msg).await.unwrap();
    c.read_u32().await.unwrap()
}

#[tokio::test]
async fn tunnel_carries_a_login_and_a_frame_with_default_client_settings() {
    let f = fixture("login").await;
    let local = free_port().await;
    let forward = format!("{local}:localhost:{}", f.rfb_port);
    // No KexAlgorithms option: this is what a plain `ssh -L` from a Mac does.
    let child = ssh(&f, &f.good_key, &["-N", "-L", &forward])
        .spawn()
        .unwrap();
    let mut c = wait_for_port(local)
        .await
        .expect("tunnel port never answered");
    assert_eq!(rfb_login(&mut c).await, 0, "security result");
    c.write_u8(0xc1).await.unwrap();
    let mut init = [0u8; 24];
    c.read_exact(&mut init).await.unwrap();
    assert_eq!(u16::from_be_bytes([init[0], init[1]]), 320);
    let mut name = vec![0u8; u32::from_be_bytes(init[20..24].try_into().unwrap()) as usize];
    c.read_exact(&mut name).await.unwrap();
    // The rest of ServerInit's Apple extension, then ask for a frame.
    c.write_all(&[3, 0, 0, 0, 0, 0, 1, 64, 0, 200])
        .await
        .unwrap();
    let mut got = vec![0u8; 320 * 200 * 4];
    tokio::time::timeout(Duration::from_secs(10), c.read_exact(&mut got))
        .await
        .expect("no frame through the tunnel")
        .unwrap();
    drop(c);
    let log = stderr_of(child).await;
    assert!(
        log.contains("kex: algorithm: mlkem768x25519-sha256"),
        "not post-quantum:\n{log}"
    );
}

#[tokio::test]
async fn classical_key_exchange_is_refused() {
    let f = fixture("kex").await;
    for kex in ["ecdh-sha2-nistp256", "curve25519-sha256"] {
        let opt = format!("KexAlgorithms={kex}");
        let (ok, _, err) = finish(&mut ssh(&f, &f.good_key, &["-N", "-o", &opt])).await;
        assert!(!ok, "{kex} was accepted");
        assert!(
            err.contains("no matching key exchange method"),
            "{kex}:\n{err}"
        );
    }
}

#[tokio::test]
async fn unknown_key_and_passwords_are_refused() {
    let f = fixture("auth").await;
    let (ok, _, err) = finish(&mut ssh(&f, &f.other_key, &["-N"])).await;
    assert!(!ok);
    assert!(err.contains("Permission denied (publickey)"), "{err}");
    // Only publickey is ever offered: no password or keyboard-interactive fallback.
    let offered: Vec<&str> = err
        .lines()
        .filter_map(|l| l.split("Authentications that can continue: ").nth(1))
        .map(str::trim)
        .collect();
    assert!(!offered.is_empty(), "{err}");
    assert!(offered.iter().all(|m| *m == "publickey"), "{offered:?}");
}

#[tokio::test]
async fn shell_and_commands_are_refused() {
    let f = fixture("exec").await;
    let marker = f.dir.join("ran");
    let cmd = format!("touch {}", marker.display());
    let (ok, out, err) = finish(ssh(&f, &f.good_key, &[]).arg(&cmd)).await;
    assert!(!ok, "a command ran: {out}\n{err}");
    assert!(!marker.exists());
    assert!(
        err.contains("Authenticated to 127.0.0.1"),
        "login should work:\n{err}"
    );
    let (ok, _, _) = finish(ssh(&f, &f.good_key, &["-s"]).arg("sftp")).await;
    assert!(!ok, "a subsystem was started");
}

#[tokio::test]
async fn forwards_to_anything_but_the_rfb_port_are_refused() {
    let f = fixture("fwd").await;
    // Something real to reach, so a refusal is the listener's doing.
    let decoy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let decoy_port = decoy.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = decoy.accept().await {
            let _ = s.write_all(b"reached").await;
        }
    });
    for target in [
        format!("localhost:{decoy_port}"),
        format!("127.0.0.1:{decoy_port}"),
        "localhost:22".to_string(),
    ] {
        let local = free_port().await;
        let forward = format!("{local}:{target}");
        let child = ssh(&f, &f.good_key, &["-N", "-L", &forward])
            .spawn()
            .unwrap();
        let mut c = wait_for_port(local).await.expect("ssh never listened");
        let mut buf = [0u8; 16];
        let n = tokio::time::timeout(Duration::from_secs(10), c.read(&mut buf))
            .await
            .expect("forward neither refused nor closed")
            .unwrap_or(0);
        assert_eq!(n, 0, "{target}: got {:?}", &buf[..n]);
        let log = stderr_of(child).await;
        assert!(log.contains("open failed"), "{target}:\n{log}");
    }
    // Remote forwarding is refused too.
    let remote = format!("{}:localhost:22", free_port().await);
    let (ok, _, err) = finish(&mut ssh(
        &f,
        &f.good_key,
        &["-N", "-o", "ExitOnForwardFailure=yes", "-R", &remote],
    ))
    .await;
    assert!(!ok, "remote forward accepted:\n{err}");
}
