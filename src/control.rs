//! A Unix socket the running server answers on, so `ennyn-vnc status`, `ennyn-vnc output`
//! and the tray can see and change it without a restart. One JSON request per line, one
//! JSON reply per line. The socket sits in a directory only the user can open.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tracing::{debug, info, warn};

use crate::backend::Selection;
use crate::config::Settings;
use crate::viewers::{ViewerInfo, Viewers};

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    Status,
    /// `None` means the only or focused monitor.
    SetOutput {
        name: Option<String>,
    },
    /// `None` disconnects everyone.
    Disconnect {
        id: Option<u64>,
    },
    /// Answers a login waiting for approval.
    Answer {
        id: u64,
        answer: crate::approval::Answer,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MonitorInfo {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub focused: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Status {
    pub version: String,
    /// `None` with `--test-pattern`.
    pub desktop: Option<String>,
    /// The configured monitor, `None` for the focused one.
    pub output: Option<String>,
    pub monitors: Vec<MonitorInfo>,
    pub viewers: Vec<ViewerInfo>,
    /// Logins waiting for the person at the machine.
    #[serde(default)]
    pub waiting: Vec<crate::approval::Pending>,
    /// The server's process; `None` from older servers.
    #[serde(default)]
    pub pid: Option<u32>,
    /// Whether `config.toml` now has settings that apply only after a restart; `None` when
    /// not known.
    #[serde(default)]
    pub needs_restart: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    Status(Status),
    /// The monitor shared from now on.
    Output(String),
    Disconnected(usize),
    /// Whether the request was still waiting.
    Answered(bool),
    Error(String),
}

/// Another server with the same config directory answers on the socket.
#[derive(Debug)]
pub struct AlreadyRunning(pub PathBuf);

impl std::fmt::Display for AlreadyRunning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "another ennyn-vnc with this config directory is running ({})",
            self.0.display()
        )
    }
}

impl std::error::Error for AlreadyRunning {}

/// What the control socket acts on.
pub struct Server {
    pub selection: Option<Arc<Selection>>,
    pub viewers: Arc<Viewers>,
    pub approvals: Arc<crate::approval::Approvals>,
    /// The config directory and the settings this server started with.
    pub settings: Option<(PathBuf, Settings)>,
}

/// The socket for the server using `config_dir`: in `$XDG_RUNTIME_DIR/ennyn-vnc`, named
/// after the config directory so test servers with their own directory do not collide.
pub fn socket_path(config_dir: &Path) -> Result<PathBuf> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .context("XDG_RUNTIME_DIR is not set")?;
    Ok(socket_path_in(Path::new(&runtime), config_dir))
}

fn socket_path_in(runtime: &Path, config_dir: &Path) -> PathBuf {
    // FNV-1a: stable across runs and builds, unlike std's hasher.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in config_dir.as_os_str().as_encoded_bytes() {
        h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
    }
    runtime
        .join("ennyn-vnc")
        .join(format!("control-{:08x}.sock", h as u32))
}

impl Server {
    /// Answers on `path` until `shutdown` resolves. A socket left behind by a server that
    /// died is replaced; a live one makes this fail.
    pub async fn run(
        self,
        path: PathBuf,
        shutdown: impl std::future::Future<Output = ()>,
    ) -> Result<()> {
        let dir = path.parent().expect("socket path has a directory");
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .with_context(|| format!("creating {}", dir.display()))?;
        }
        if path.exists() {
            if UnixStream::connect(&path).await.is_ok() {
                return Err(AlreadyRunning(path).into());
            }
            let _ = std::fs::remove_file(&path);
        }
        let listener =
            UnixListener::bind(&path).with_context(|| format!("binding {}", path.display()))?;
        info!(path = %path.display(), "control socket ready");
        let me = Arc::new(self);
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                _ = &mut shutdown => break,
                conn = listener.accept() => match conn {
                    Ok((stream, _)) => {
                        let me = me.clone();
                        tokio::spawn(async move {
                            if let Err(e) = me.serve_client(stream).await {
                                debug!("control client: {e:#}");
                            }
                        });
                    }
                    Err(e) => warn!("control socket accept failed: {e}"),
                },
            }
        }
        let _ = std::fs::remove_file(&path);
        Ok(())
    }

    async fn serve_client(self: Arc<Self>, stream: UnixStream) -> Result<()> {
        let (rd, mut wr) = stream.into_split();
        let mut lines = BufReader::new(rd).lines();
        while let Some(line) = lines.next_line().await? {
            let reply = match serde_json::from_str::<Request>(&line) {
                Ok(req) => {
                    let me = self.clone();
                    tokio::task::spawn_blocking(move || me.handle(req)).await?
                }
                Err(e) => Reply::Error(format!("bad request: {e}")),
            };
            let mut out = serde_json::to_vec(&reply)?;
            out.push(b'\n');
            wr.write_all(&out).await?;
        }
        Ok(())
    }

    fn handle(&self, req: Request) -> Reply {
        match req {
            Request::Status => Reply::Status(self.status()),
            Request::SetOutput { name } => match &self.selection {
                None => Reply::Error("this server shares a test pattern".into()),
                Some(sel) => match sel.set(name) {
                    Ok(m) => Reply::Output(m.name),
                    Err(e) => Reply::Error(format!("{e:#}")),
                },
            },
            Request::Disconnect { id } => Reply::Disconnected(self.viewers.kick(id)),
            Request::Answer { id, answer } => Reply::Answered(self.approvals.answer(id, answer)),
        }
    }

    fn status(&self) -> Status {
        let (desktop, output, monitors) = match &self.selection {
            None => (None, None, Vec::new()),
            Some(sel) => {
                let monitors = crate::backend::monitors(sel.desktop())
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|m| !m.disabled)
                    .map(|m| MonitorInfo {
                        name: m.name,
                        width: m.width,
                        height: m.height,
                        focused: m.focused,
                    })
                    .collect();
                (Some(sel.desktop().to_string()), sel.wanted(), monitors)
            }
        };
        Status {
            version: env!("CARGO_PKG_VERSION").into(),
            desktop,
            output,
            monitors,
            viewers: self.viewers.list(),
            waiting: self.approvals.pending(),
            pid: Some(std::process::id()),
            needs_restart: self
                .settings
                .as_ref()
                .and_then(|(dir, s)| Some(s.needs_restart(&Settings::load(dir).ok()?))),
        }
    }
}

/// Sends one request to the server using `config_dir` and waits for the reply.
pub fn request(config_dir: &Path, req: &Request) -> Result<Reply> {
    request_timeout(config_dir, req, std::time::Duration::from_secs(10))
}

/// `request` with a limit on how long to wait for the reply.
pub fn request_timeout(
    config_dir: &Path,
    req: &Request,
    timeout: std::time::Duration,
) -> Result<Reply> {
    use std::io::{BufRead, Write};
    let path = socket_path(config_dir)?;
    let mut stream = std::os::unix::net::UnixStream::connect(&path)
        .with_context(|| format!("no running ennyn-vnc answers on {}", path.display()))?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    let mut line = serde_json::to_vec(req)?;
    line.push(b'\n');
    stream.write_all(&line)?;
    let mut reply = String::new();
    std::io::BufReader::new(stream).read_line(&mut reply)?;
    serde_json::from_str(&reply).context("reading the server's reply")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_and_replies_are_one_json_line() {
        let r = serde_json::to_string(&Request::SetOutput {
            name: Some("DP-3".into()),
        })
        .unwrap();
        assert_eq!(r, r#"{"cmd":"set_output","name":"DP-3"}"#);
        let r: Request = serde_json::from_str(r#"{"cmd":"disconnect","id":null}"#).unwrap();
        assert!(matches!(r, Request::Disconnect { id: None }));
        let r = serde_json::to_string(&Reply::Output("DP-1".into())).unwrap();
        assert_eq!(r, r#"{"output":"DP-1"}"#);
    }

    #[test]
    fn socket_path_depends_on_the_config_dir() {
        let run = Path::new("/run/user/1000");
        let a = socket_path_in(run, Path::new("/home/a/.config/ennyn-vnc"));
        let b = socket_path_in(run, Path::new("/tmp/test-config"));
        assert_ne!(a, b);
        assert_eq!(a.parent().unwrap(), Path::new("/run/user/1000/ennyn-vnc"));
        assert_eq!(
            a,
            socket_path_in(run, Path::new("/home/a/.config/ennyn-vnc"))
        );
    }

    #[tokio::test]
    async fn status_and_disconnect_over_the_socket() {
        let dir = std::env::temp_dir().join(format!("ennyn-control-{}", std::process::id()));
        let path = dir.join("c.sock");
        let viewers = Arc::new(Viewers::default());
        let member = viewers.join(7, "127.0.0.1:5000".parse().unwrap(), "ana");
        let server = Server {
            selection: None,
            viewers: viewers.clone(),
            approvals: Arc::default(),
            settings: Some((dir.clone(), Settings::default())),
        };
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(server.run(path.clone(), async {
            let _ = stopped.await;
        }));
        while !path.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let ask = |req: Request| {
            let path = path.clone();
            tokio::task::spawn_blocking(move || {
                use std::io::{BufRead, Write};
                let mut s = std::os::unix::net::UnixStream::connect(path).unwrap();
                let mut l = serde_json::to_vec(&req).unwrap();
                l.push(b'\n');
                s.write_all(&l).unwrap();
                let mut reply = String::new();
                std::io::BufReader::new(s).read_line(&mut reply).unwrap();
                serde_json::from_str::<Reply>(&reply).unwrap()
            })
        };
        match ask(Request::Status).await.unwrap() {
            Reply::Status(s) => {
                assert_eq!(s.viewers.len(), 1);
                assert_eq!(s.viewers[0].user, "ana");
                assert_eq!(s.desktop, None);
                assert_eq!(s.pid, Some(std::process::id()));
                assert_eq!(s.needs_restart, Some(false));
            }
            r => panic!("{r:?}"),
        }
        // Edited under the running server.
        std::fs::write(dir.join("config.toml"), "approve = true\n").unwrap();
        assert!(matches!(
            ask(Request::Status).await.unwrap(),
            Reply::Status(Status {
                needs_restart: Some(true),
                ..
            })
        ));
        assert!(matches!(
            ask(Request::SetOutput { name: None }).await.unwrap(),
            Reply::Error(_)
        ));
        assert!(matches!(
            ask(Request::Disconnect { id: None }).await.unwrap(),
            Reply::Disconnected(1)
        ));
        member.kicked.notified().await;
        stop.send(()).unwrap();
        task.await.unwrap().unwrap();
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
