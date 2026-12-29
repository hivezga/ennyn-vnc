// From wayshare (https://github.com/wesleygrimes/wayshare) at commit 257791a4, Apache-2.0.
// See NOTICE. Changes for Ennyn-vnc, if any, are listed below this line.
// Ennyn-vnc: split `run` into `authenticate` and `init` so the session can create its frame
// source only after login; a connection that closes or idles before choosing a security
// type ends quietly (Screen Sharing opens one such connection per login while its
// credential prompt is up, and launcher port checks open more); the time limit starts at
// the selection byte, not at connect. Pre-login connections are bounded: 10 s for the
// version, 15 min for the selection, and at most MAX_PENDING at once (oldest closed first).
// The DH password check runs off the async workers, one at a time across all connections,
// and a wrong password holds that turn for FAIL_DELAY, so guessing stays near one a second
// however many connections try (the server may face a LAN or VPN, not only loopback).
// Message 23 is advertised, so Screen Sharing sends trackpad scrolling in points.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tracing::{debug, info, warn};

use super::dh::{self, DhServer, KEY_LEN};
use super::pixel::PixelFormat;
use super::srp::{self, BufReader, BufWriter, VerifierRecord};
use crate::auth::Authenticator;

pub const SERVER_VERSION: &[u8; 12] = b"RFB 003.889\n";
pub const SECURITY_DH: u8 = 30;
pub const SECURITY_SRP: u8 = 36;

pub const CLIENT_FLAG_SHARED: u8 = 0x01;
pub const CLIENT_FLAG_APPLE: u8 = 0x80;

/// Client message types always advertised in the extended ServerInit bitmap.
pub const BASE_CLIENT_MESSAGES: &[u8] = &[0, 2, 3, 4, 5, 6, 9, 23, 33];
pub const MSG_SET_ENCRYPTION: u8 = 18;
pub const MSG_MEDIA_STREAM_CONFIG: u8 = 28;
pub const MSG_SET_DISPLAY_CONFIG: u8 = 29;
pub const MAX_DISPLAYS: u32 = 1;

const EXT_HEADER_LEN: usize = 22;
const MAX_NAME_FIELD: usize = 1024;
const MAX_SRP_MESSAGE: usize = 0x8000;

#[derive(Clone, Default)]
pub struct AuthConfig {
    pub srp: Option<VerifierRecord>,
    pub dh: Option<Arc<dyn Authenticator>>,
}

impl AuthConfig {
    pub fn security_types(&self) -> Vec<u8> {
        let mut types = Vec::new();
        if self.srp.is_some() {
            types.push(SECURITY_SRP);
        }
        if self.dh.is_some() {
            types.push(SECURITY_DH);
        }
        types
    }
}

pub struct Session {
    pub username: String,
    pub session_key: [u8; 16],
    pub client_flags: u8,
}

pub struct Authenticated {
    pub username: String,
    pub session_key: [u8; 16],
    /// The person at the machine allowed watching only.
    pub view_only: bool,
}

/// Someone at the machine must allow each login (`approve = true`).
pub struct Gate {
    pub approvals: Arc<crate::approval::Approvals>,
    pub peer: Option<std::net::IpAddr>,
}

/// How long a connection may sit before choosing a security type. Screen Sharing holds its
/// first connection open, silent, for as long as the credential prompt is on screen.
pub const PROMPT_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// Limit for each later phase: the login exchange, then ClientInit.
pub const PHASE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a new connection may take to send its version. Screen Sharing sends it at once.
pub const VERSION_TIMEOUT: Duration = Duration::from_secs(10);
/// Connections that may wait for a security type at once. Screen Sharing needs one per
/// login (the one behind its password prompt) plus the one that logs in.
pub const MAX_PENDING: usize = 8;
/// Wait after a wrong name or password before answering, to slow guessing. The check's turn
/// is held meanwhile, so this limits guesses from all connections together.
const FAIL_DELAY: Duration = Duration::from_secs(1);

/// Connections that have not logged in yet. Past the limit the oldest is closed, so idle
/// connections cannot pile up, while a client that is about to log in (the newest) is kept.
#[derive(Clone)]
pub struct PendingSlots {
    pending: Arc<Mutex<Pending>>,
    /// One password check at a time (each Argon2id check takes about 19 MiB); a wrong one
    /// keeps the turn for FAIL_DELAY.
    turn: Arc<tokio::sync::Mutex<()>>,
}

struct Pending {
    max: usize,
    next: u64,
    queue: VecDeque<(u64, tokio::sync::oneshot::Sender<()>)>,
}

impl PendingSlots {
    pub fn new(max: usize) -> Self {
        Self {
            pending: Arc::new(Mutex::new(Pending {
                max: max.max(1),
                next: 0,
                queue: VecDeque::new(),
            })),
            turn: Arc::default(),
        }
    }

    /// Takes a slot; the receiver fires if the slot is taken back for a newer connection.
    fn enter(&self) -> (PendingGuard, tokio::sync::oneshot::Receiver<()>) {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let mut p = self.pending.lock().unwrap();
        while p.queue.len() >= p.max {
            if let Some((_, old)) = p.queue.pop_front() {
                let _ = old.send(());
            }
        }
        let id = p.next;
        p.next += 1;
        p.queue.push_back((id, tx));
        (
            PendingGuard {
                slots: self.clone(),
                id,
            },
            rx,
        )
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.pending.lock().unwrap().queue.len()
    }
}

impl Default for PendingSlots {
    fn default() -> Self {
        Self::new(MAX_PENDING)
    }
}

struct PendingGuard {
    slots: PendingSlots,
    id: u64,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        let mut p = self.slots.pending.lock().unwrap();
        p.queue.retain(|(id, _)| *id != self.id);
    }
}

/// True for the ways a peer goes away without having said anything wrong.
fn is_hangup(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::*;
    matches!(
        e.kind(),
        UnexpectedEof | ConnectionReset | ConnectionAborted | BrokenPipe
    )
}

pub async fn run<S>(
    stream: &mut S,
    auth: &AuthConfig,
    width: u16,
    height: u16,
    pixel_format: &PixelFormat,
    name: &str,
    server_cmds: &[u8],
) -> Result<Option<Session>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let Some(a) = authenticate(stream, auth).await? else {
        return Ok(None);
    };
    let client_flags = init(stream, width, height, pixel_format, name, server_cmds).await?;
    Ok(Some(Session {
        username: a.username,
        session_key: a.session_key,
        client_flags,
    }))
}

/// Version exchange and login, with a pre-login slot of its own (no shared limit).
pub async fn authenticate<S>(stream: &mut S, auth: &AuthConfig) -> Result<Option<Authenticated>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    authenticate_with(stream, auth, &PendingSlots::new(1), None).await
}

/// Version exchange and login. `None` means the connection ended without an attempt:
/// a non-Apple client was turned away, or the peer left, idled or was displaced by newer
/// connections (see [`PendingSlots`]) before choosing a type.
pub async fn authenticate_with<S>(
    stream: &mut S,
    auth: &AuthConfig,
    pending: &PendingSlots,
    gate: Option<&Gate>,
) -> Result<Option<Authenticated>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let types = auth.security_types();
    ensure!(!types.is_empty(), "no authentication method configured");
    let (slot, mut displaced) = pending.enter();
    let mut version = [0u8; 12];
    let opened = async {
        stream.write_all(SERVER_VERSION).await?;
        stream.read_exact(&mut version).await
    };
    let opened = tokio::select! {
        r = tokio::time::timeout(VERSION_TIMEOUT, opened) => r,
        _ = &mut displaced => {
            debug!("closed: too many connections waiting to log in");
            return Ok(None);
        }
    };
    match opened {
        Ok(Ok(_)) => {}
        Ok(Err(e)) if is_hangup(&e) => {
            debug!("closed before sending a version (port check)");
            return Ok(None);
        }
        Ok(Err(e)) => return Err(e).context("reading client version"),
        Err(_) => {
            debug!("no version within {VERSION_TIMEOUT:?}");
            return Ok(None);
        }
    }
    debug!(client_version = ?String::from_utf8_lossy(&version), "ProtocolVersion");
    let (major, minor) = parse_version(&version)?;

    if !(major == 3 && (minor == 888 || minor == 889)) {
        warn!(major, minor, "non-Apple client, rejecting");
        let reason = b"this server requires the macOS Screen Sharing client";
        if minor >= 7 {
            stream.write_u8(0).await?;
        } else {
            stream.write_u32(0).await?;
        }
        stream.write_u32(reason.len() as u32).await?;
        stream.write_all(reason).await?;
        stream.flush().await?;
        return Ok(None);
    }

    let mut offer = vec![types.len() as u8];
    offer.extend_from_slice(&types);
    stream.write_all(&offer).await?;
    debug!(?types, "offered security types");

    let selected = tokio::select! {
        r = tokio::time::timeout(PROMPT_TIMEOUT, stream.read_u8()) => r,
        _ = &mut displaced => {
            debug!("closed: too many connections waiting to log in");
            return Ok(None);
        }
    };
    let selected = match selected {
        Ok(Ok(t)) => t,
        Ok(Err(e)) if is_hangup(&e) => {
            debug!("closed without choosing a security type (credential prompt connection)");
            return Ok(None);
        }
        Ok(Err(e)) => return Err(e).context("reading selected security type"),
        Err(_) => {
            debug!("no security type chosen within {PROMPT_TIMEOUT:?}");
            return Ok(None);
        }
    };
    drop(slot);
    debug!(selected, "client selected security type");
    let login = async {
        match (selected, &auth.srp, &auth.dh) {
            (SECURITY_SRP, Some(rec), _) => srp_auth(stream, rec).await,
            (30..=32, _, Some(dh)) => dh_auth(stream, dh.clone(), &pending.turn).await,
            _ => {
                fail(stream, "unsupported security type").await?;
                bail!("client selected unsupported security type {selected}");
            }
        }
    };
    let (username, session_key) = tokio::time::timeout(PHASE_TIMEOUT, login)
        .await
        .map_err(|_| anyhow::anyhow!("login timed out after {PHASE_TIMEOUT:?}"))??;
    // The password was right; the person at the machine may still have to agree. The
    // result goes out only after that, so a refusal reads as a failed login.
    let view_only = match gate {
        None => false,
        Some(g) => match ask_while_connected(stream, g, &username).await? {
            crate::approval::Answer::Control => false,
            crate::approval::Answer::ViewOnly => true,
            crate::approval::Answer::Deny => {
                fail(
                    stream,
                    "the person at this computer did not allow the connection",
                )
                .await?;
                bail!("login by {username:?} was not allowed");
            }
        },
    };
    stream.write_u32(0).await?;
    info!(user = %username, method = selected, view_only, "authenticated");
    Ok(Some(Authenticated {
        username,
        session_key,
        view_only,
    }))
}

/// Waits for the person at the machine, giving up (and withdrawing the request) if the
/// viewer disconnects meanwhile. Screen Sharing sends nothing until it gets the result, so
/// anything readable here is the connection closing.
async fn ask_while_connected<S>(
    stream: &mut S,
    gate: &Gate,
    username: &str,
) -> Result<crate::approval::Answer>
where
    S: AsyncRead + Unpin,
{
    let mut probe = [0u8; 1];
    tokio::select! {
        a = gate.approvals.ask(username, gate.peer) => Ok(a),
        r = stream.read(&mut probe) => match r {
            Ok(0) | Err(_) => bail!("the viewer left while waiting for approval"),
            Ok(_) => bail!("the viewer sent data while waiting for approval"),
        },
    }
}

/// ClientInit and ServerInit. Returns the client's flags byte.
pub async fn init<S>(
    stream: &mut S,
    width: u16,
    height: u16,
    pixel_format: &PixelFormat,
    name: &str,
    server_cmds: &[u8],
) -> Result<u8>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let client_flags = tokio::time::timeout(PHASE_TIMEOUT, stream.read_u8())
        .await
        .map_err(|_| anyhow::anyhow!("no ClientInit within {PHASE_TIMEOUT:?}"))?
        .context("reading ClientInit")?;
    debug!(
        client_flags = format_args!("{client_flags:#04x}"),
        "ClientInit"
    );
    let apple = client_flags & CLIENT_FLAG_APPLE != 0;
    stream
        .write_all(&server_init(
            width,
            height,
            pixel_format,
            name,
            apple,
            server_cmds,
        ))
        .await?;
    stream.flush().await?;
    debug!(width, height, apple, "sent ServerInit");
    Ok(client_flags)
}

/// Runs a password check on the blocking pool, one at a time: a check may be slow on purpose
/// (Argon2id) and must not hold up other sessions. A wrong one keeps the turn for FAIL_DELAY.
async fn verify_off_runtime(
    turn: &tokio::sync::Mutex<()>,
    auth: Arc<dyn Authenticator>,
    username: &str,
    password: &[u8],
) -> Result<bool> {
    let _turn = turn.lock().await;
    let (username, password) = (username.to_string(), password.to_vec());
    let ok = tokio::task::spawn_blocking(move || auth.verify(&username, &password)).await?;
    if !ok {
        tokio::time::sleep(FAIL_DELAY).await;
    }
    Ok(ok)
}

async fn dh_auth<S>(
    stream: &mut S,
    auth: Arc<dyn Authenticator>,
    turn: &tokio::sync::Mutex<()>,
) -> Result<(String, [u8; 16])>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let dh = DhServer::new();
    let mut msg = Vec::with_capacity(4 + 2 * KEY_LEN);
    msg.extend_from_slice(&dh::GENERATOR.to_be_bytes());
    msg.extend_from_slice(&(KEY_LEN as u16).to_be_bytes());
    msg.extend_from_slice(&dh.prime_bytes());
    msg.extend_from_slice(&dh.public);
    stream.write_all(&msg).await?;
    debug!(g = dh::GENERATOR, key_len = KEY_LEN, "sent DH parameters");

    let mut reply = [0u8; 128 + KEY_LEN];
    stream
        .read_exact(&mut reply)
        .await
        .context("reading DH response")?;
    debug!("received DH response");

    let key = match dh.session_key(&reply[128..]) {
        Ok(k) => k,
        Err(e) => {
            fail(stream, "authentication failed").await?;
            return Err(e);
        }
    };
    let creds = match dh::decrypt_credentials(&key, reply[..128].try_into().unwrap()) {
        Ok(c) => c,
        Err(e) => {
            fail(stream, "authentication failed").await?;
            return Err(e.context("decrypting credentials"));
        }
    };
    if !verify_off_runtime(turn, auth, &creds.username, &creds.password).await? {
        fail(stream, "authentication failed").await?;
        bail!("authentication failed for user {:?}", creds.username);
    }
    Ok((creds.username, key))
}

async fn read_srp_message<S: AsyncRead + Unpin>(stream: &mut S) -> Result<Vec<u8>> {
    let len = stream.read_u32().await? as usize;
    ensure!(len < MAX_SRP_MESSAGE, "SRP message length {len} too large");
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf).await?;
    Ok(buf)
}

async fn write_srp_message<S: AsyncWrite + Unpin>(stream: &mut S, buf: &[u8]) -> Result<()> {
    stream.write_u32(buf.len() as u32).await?;
    stream.write_all(buf).await?;
    stream.flush().await?;
    Ok(())
}

async fn srp_auth<S>(stream: &mut S, rec: &VerifierRecord) -> Result<(String, [u8; 16])>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let msg = read_srp_message(stream)
        .await
        .context("reading SRP step 1")?;
    let mut r = BufReader::new(&msg)?;
    let (authid, userid, sid, cn) = (r.s()?, r.s()?, r.s()?, r.o()?.to_vec());
    r.finish()?;
    debug!(?authid, ?userid, ?sid, cn_len = cn.len(), "SRP step 1");
    let username = if userid.is_empty() { authid } else { userid };

    // An unknown user gets a throwaway verifier so the failure looks like a bad password.
    let known = username == rec.username;
    let decoy;
    let rec = if known {
        rec
    } else {
        decoy = VerifierRecord::generate(&username, b"", rec.iterations);
        &decoy
    };
    let server = srp::Server::new(rec);
    let challenge = BufWriter::default()
        .c(0)
        .m(&srp::modulus())
        .m_bytes(&[srp::GENERATOR])
        .o(&server.salt)
        .m(server.public())
        .q(server.iterations as u64)
        .s(srp::SERVER_OPTIONS)
        .finish();
    write_srp_message(stream, &challenge).await?;
    debug!(iterations = server.iterations, "sent SRP challenge");

    let msg = read_srp_message(stream)
        .await
        .context("reading SRP step 3")?;
    let mut r = BufReader::new(&msg)?;
    let (a, m1, options, civ) = (r.m()?.to_vec(), r.o()?.to_vec(), r.s()?, r.o()?.to_vec());
    r.finish()?;
    debug!(a_len = a.len(), m1_len = m1.len(), %options, civ_len = civ.len(), "SRP step 3");

    let result = server.verify(&a, &m1).and_then(|v| {
        ensure!(known, "unknown user");
        Ok(v)
    });
    let verified = match result {
        Ok(v) => v,
        Err(e) => {
            stream.write_all(&[0, 0, 0, 1, 0]).await?;
            stream.flush().await?;
            bail!("SRP authentication failed for user {username:?}: {e}");
        }
    };
    let mut siv = [0u8; 16];
    rand::fill(&mut siv[..]);
    let reply = BufWriter::default()
        .o(&verified.m2)
        .o(&siv)
        .s("")
        .u(0)
        .finish();
    write_srp_message(stream, &reply).await?;
    debug!("sent SRP M2");
    Ok((username, srp::rfb_session_key(&verified.key)))
}

async fn fail<S: AsyncWrite + Unpin>(stream: &mut S, reason: &str) -> Result<()> {
    stream.write_u32(1).await?;
    stream.write_u32(reason.len() as u32).await?;
    stream.write_all(reason.as_bytes()).await?;
    stream.flush().await?;
    Ok(())
}

fn parse_version(v: &[u8; 12]) -> Result<(u32, u32)> {
    let s = std::str::from_utf8(v).ok();
    let parsed = s.and_then(|s| {
        let rest = s.strip_prefix("RFB ")?.strip_suffix('\n')?;
        let (a, b) = rest.split_once('.')?;
        Some((a.parse().ok()?, b.parse().ok()?))
    });
    parsed.with_context(|| format!("malformed client version {v:02x?}"))
}

pub fn server_cmds_bitmap(types: &[u8]) -> [u8; 16] {
    let mut bits = [0u8; 16];
    for &t in types {
        bits[t as usize / 8] |= 0x80 >> (t % 8);
    }
    bits
}

pub fn server_init(
    width: u16,
    height: u16,
    pf: &PixelFormat,
    name: &str,
    apple: bool,
    server_cmds: &[u8],
) -> Vec<u8> {
    let mut name_field = Vec::new();
    let max_name = if apple {
        MAX_NAME_FIELD - EXT_HEADER_LEN
    } else {
        MAX_NAME_FIELD
    };
    let mut end = name.len().min(max_name);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    if apple {
        name_field.extend_from_slice(&0u16.to_be_bytes());
        name_field.extend_from_slice(&(MAX_DISPLAYS << 5).to_be_bytes());
        name_field.extend_from_slice(&server_cmds_bitmap(server_cmds));
    }
    name_field.extend_from_slice(&name.as_bytes()[..end]);

    let mut out = Vec::with_capacity(24 + name_field.len());
    out.extend_from_slice(&width.to_be_bytes());
    out.extend_from_slice(&height.to_be_bytes());
    out.extend_from_slice(&pf.to_bytes());
    out.extend_from_slice(&(name_field.len() as u32).to_be_bytes());
    out.extend_from_slice(&name_field);
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::auth::StaticPassword;
    use crate::rfb::dh::tests::client_respond;
    use crate::rfb::srp::tests::Client as SrpClient;
    use num_bigint::BigUint;
    use sha2::Digest;

    fn dh_config() -> AuthConfig {
        AuthConfig {
            dh: Some(Arc::new(StaticPassword::new("wes", "pw"))),
            srp: None,
        }
    }

    /// Opens a connection that reads the offer and then sits silent, like the Mac's prompt
    /// connection. Returns the client end and the server task.
    async fn idle_client(
        pending: &PendingSlots,
    ) -> (
        tokio::io::DuplexStream,
        tokio::task::JoinHandle<Result<Option<Authenticated>>>,
    ) {
        let (mut client, mut server) = tokio::io::duplex(4096);
        let (auth, pending) = (dh_config(), pending.clone());
        let srv =
            tokio::spawn(
                async move { authenticate_with(&mut server, &auth, &pending, None).await },
            );
        let mut hello = [0u8; 12];
        client.read_exact(&mut hello).await.unwrap();
        client.write_all(b"RFB 003.889\n").await.unwrap();
        let mut offer = [0u8; 2];
        client.read_exact(&mut offer).await.unwrap();
        (client, srv)
    }

    #[tokio::test]
    async fn oldest_idle_connection_is_closed_past_the_limit() {
        let pending = PendingSlots::new(2);
        let (mut first, first_srv) = idle_client(&pending).await;
        let (_second, second_srv) = idle_client(&pending).await;
        assert_eq!(pending.len(), 2);
        let (_third, third_srv) = idle_client(&pending).await;
        assert!(first_srv.await.unwrap().unwrap().is_none());
        let mut b = [0u8; 1];
        assert_eq!(first.read(&mut b).await.unwrap(), 0, "first was not closed");
        assert!(!second_srv.is_finished() && !third_srv.is_finished());
        assert_eq!(pending.len(), 2);
        // A connection that logs in gives its slot back.
        drop(_second);
        assert!(second_srv.await.unwrap().unwrap().is_none());
        assert_eq!(pending.len(), 1);
    }

    #[tokio::test]
    async fn a_login_still_works_with_the_limit_full() {
        let pending = PendingSlots::new(2);
        let _idle = [idle_client(&pending).await, idle_client(&pending).await];
        let (mut client, mut server) = tokio::io::duplex(4096);
        let (auth, p) = (dh_config(), pending.clone());
        let srv =
            tokio::spawn(async move { authenticate_with(&mut server, &auth, &p, None).await });
        assert_eq!(drive_client(&mut client, "wes", "pw").await.unwrap(), 0);
        assert!(srv.await.unwrap().unwrap().is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn silent_connection_is_dropped_after_the_version_timeout() {
        let (_client, mut server) = tokio::io::duplex(4096);
        let auth = dh_config();
        let srv = tokio::spawn(async move { authenticate(&mut server, &auth).await });
        tokio::time::sleep(VERSION_TIMEOUT - Duration::from_secs(1)).await;
        assert!(!srv.is_finished());
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(srv.await.unwrap().unwrap().is_none());
    }

    struct SlowPassword;
    impl Authenticator for SlowPassword {
        fn verify(&self, user: &str, pass: &[u8]) -> bool {
            std::thread::sleep(Duration::from_millis(400));
            user == "wes" && pass == b"pw"
        }
    }

    /// On a single-threaded runtime an inline check would stop every other task.
    #[tokio::test(flavor = "current_thread")]
    async fn password_check_does_not_block_other_tasks() {
        let ticks = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let t = ticks.clone();
        let ticker = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(10)).await;
                t.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        });
        let (mut client, mut server) = tokio::io::duplex(4096);
        let auth = AuthConfig {
            dh: Some(Arc::new(SlowPassword)),
            srp: None,
        };
        let srv = tokio::spawn(async move { authenticate(&mut server, &auth).await });
        assert_eq!(drive_client(&mut client, "wes", "pw").await.unwrap(), 0);
        assert!(srv.await.unwrap().unwrap().is_some());
        ticker.abort();
        let n = ticks.load(std::sync::atomic::Ordering::Relaxed);
        assert!(
            n >= 10,
            "other tasks ran only {n} times during a 400 ms check"
        );
    }

    #[tokio::test]
    async fn the_person_at_the_machine_decides() {
        use crate::approval::{Answer, Approvals};
        for (answer, ok, view_only) in [
            (Answer::Control, true, false),
            (Answer::ViewOnly, true, true),
            (Answer::Deny, false, false),
        ] {
            let approvals = Arc::new(Approvals::default());
            let (mut client, mut server) = tokio::io::duplex(4096);
            let auth = dh_config();
            let gate = Gate {
                approvals: approvals.clone(),
                peer: None,
            };
            let srv = tokio::spawn(async move {
                authenticate_with(&mut server, &auth, &PendingSlots::new(1), Some(&gate)).await
            });
            let answerer = tokio::spawn(async move {
                while approvals.pending().is_empty() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                assert_eq!(approvals.pending()[0].user, "wes");
                approvals.answer(approvals.pending()[0].id, answer);
            });
            let status = drive_client(&mut client, "wes", "pw").await.unwrap();
            answerer.await.unwrap();
            assert_eq!(status == 0, ok, "{answer:?}");
            match srv.await.unwrap() {
                Ok(Some(a)) => assert_eq!(a.view_only, view_only),
                Ok(None) => panic!("no login"),
                Err(e) => assert!(!ok, "{e:#}"),
            }
        }
    }

    #[tokio::test]
    async fn a_viewer_leaving_withdraws_its_approval_request() {
        use crate::approval::Approvals;
        let approvals = Arc::new(Approvals::default());
        let (mut client, mut server) = tokio::io::duplex(4096);
        let auth = dh_config();
        let gate = Gate {
            approvals: approvals.clone(),
            peer: None,
        };
        let srv = tokio::spawn(async move {
            authenticate_with(&mut server, &auth, &PendingSlots::new(1), Some(&gate)).await
        });
        // Log in, then hang up while the request waits.
        let login = tokio::spawn(async move {
            let _ = drive_client(&mut client, "wes", "pw").await;
        });
        while approvals.pending().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        login.abort();
        let _ = login.await;
        assert!(srv.await.unwrap().is_err());
        assert!(approvals.pending().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn wrong_password_answer_is_delayed() {
        let (mut client, mut server) = tokio::io::duplex(4096);
        let auth = dh_config();
        let srv = tokio::spawn(async move { authenticate(&mut server, &auth).await });
        let start = tokio::time::Instant::now();
        assert_ne!(drive_client(&mut client, "wes", "wrong").await.unwrap(), 0);
        assert!(start.elapsed() >= FAIL_DELAY);
        assert!(srv.await.unwrap().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn wrong_passwords_wait_their_turn_across_connections() {
        let pending = PendingSlots::new(4);
        let start = tokio::time::Instant::now();
        let guesses: Vec<_> = (0..3)
            .map(|_| {
                let pending = pending.clone();
                tokio::spawn(async move {
                    let (mut client, mut server) = tokio::io::duplex(4096);
                    let auth = dh_config();
                    let srv = tokio::spawn(async move {
                        authenticate_with(&mut server, &auth, &pending, None).await
                    });
                    assert_ne!(drive_client(&mut client, "wes", "wrong").await.unwrap(), 0);
                    assert!(srv.await.unwrap().is_err());
                })
            })
            .collect();
        for g in guesses {
            g.await.unwrap();
        }
        assert!(start.elapsed() >= FAIL_DELAY * 3);
    }

    fn both_config() -> AuthConfig {
        AuthConfig {
            srp: Some(VerifierRecord::generate("wes", b"pw", 1000)),
            ..dh_config()
        }
    }

    #[test]
    fn bitmap_matches_legacy_preset() {
        let bits = server_cmds_bitmap(&[0, 2, 3, 4, 5, 6]);
        assert_eq!(bits[0], 0xbe);
        assert!(bits[1..].iter().all(|&b| b == 0));
        let base = server_cmds_bitmap(BASE_CLIENT_MESSAGES);
        assert_eq!(&base[..5], &[0xbe, 0x40, 0x01, 0, 0x40]);
        let hp = server_cmds_bitmap(&[18, 28]);
        assert_eq!(hp[2], 0x20);
        assert_eq!(hp[3], 0x08);
    }

    #[test]
    fn extended_server_init_layout() {
        let si = server_init(
            1920,
            1080,
            &PixelFormat::NATIVE,
            "wayshare",
            true,
            BASE_CLIENT_MESSAGES,
        );
        assert_eq!(&si[0..4], &[0x07, 0x80, 0x04, 0x38]);
        assert_eq!(&si[4..20], &PixelFormat::NATIVE.to_bytes());
        let name_len = u32::from_be_bytes(si[20..24].try_into().unwrap()) as usize;
        assert_eq!(name_len, 22 + 8);
        assert_eq!(si.len(), 24 + name_len);
        let field = &si[24..];
        assert_eq!(&field[0..2], &[0, 0]);
        let flags = u32::from_be_bytes(field[2..6].try_into().unwrap());
        assert_eq!(flags, 0x20);
        assert_eq!(flags & 0x08, 0);
        assert_eq!(&field[6..22], &server_cmds_bitmap(BASE_CLIENT_MESSAGES));
        assert_eq!(&field[22..], b"wayshare");
    }

    #[test]
    fn extended_server_init_name_bounds() {
        let si = server_init(800, 600, &PixelFormat::NATIVE, "", true, &[]);
        assert_eq!(u32::from_be_bytes(si[20..24].try_into().unwrap()), 22);
        let long = "x".repeat(5000);
        let si = server_init(800, 600, &PixelFormat::NATIVE, &long, true, &[]);
        assert!(u32::from_be_bytes(si[20..24].try_into().unwrap()) < 1025);
    }

    pub(crate) async fn drive_client<S: AsyncRead + AsyncWrite + Unpin>(
        client: &mut S,
        user: &str,
        pass: &str,
    ) -> Result<u32> {
        Ok(drive_client_key(client, user, pass).await?.0)
    }

    /// As `drive_client`, also returning the DH session key.
    pub(crate) async fn drive_client_key<S: AsyncRead + AsyncWrite + Unpin>(
        client: &mut S,
        user: &str,
        pass: &str,
    ) -> Result<(u32, [u8; 16])> {
        let mut v = [0u8; 12];
        client.read_exact(&mut v).await?;
        assert_eq!(&v, SERVER_VERSION);
        client.write_all(b"RFB 003.889\n").await?;
        let mut types = [0u8; 2];
        client.read_exact(&mut types).await?;
        assert_eq!(types, [1, 30]);
        client.write_u8(30).await?;
        let g = client.read_u16().await?;
        let key_len = client.read_u16().await? as usize;
        let mut p = vec![0u8; key_len];
        let mut y = vec![0u8; key_len];
        client.read_exact(&mut p).await?;
        client.read_exact(&mut y).await?;
        let (msg, key) = client_respond(g, &p, &y, user, pass);
        client.write_all(&msg).await?;
        Ok((client.read_u32().await?, key))
    }

    #[tokio::test]
    async fn full_handshake_success() {
        let (mut client, mut server) = tokio::io::duplex(4096);
        let auth = dh_config();
        let srv = tokio::spawn(async move {
            run(
                &mut server,
                &auth,
                640,
                480,
                &PixelFormat::NATIVE,
                "test",
                BASE_CLIENT_MESSAGES,
            )
            .await
        });
        assert_eq!(drive_client(&mut client, "wes", "pw").await.unwrap(), 0);
        client
            .write_u8(CLIENT_FLAG_APPLE | CLIENT_FLAG_SHARED)
            .await
            .unwrap();
        let mut init = [0u8; 24 + 22 + 4];
        client.read_exact(&mut init).await.unwrap();
        assert_eq!(&init[46..], b"test");
        let session = srv.await.unwrap().unwrap().unwrap();
        assert_eq!(session.username, "wes");
    }

    #[tokio::test]
    async fn full_handshake_bad_password() {
        let (mut client, mut server) = tokio::io::duplex(4096);
        let auth = dh_config();
        let srv = tokio::spawn(async move {
            run(
                &mut server,
                &auth,
                640,
                480,
                &PixelFormat::NATIVE,
                "test",
                BASE_CLIENT_MESSAGES,
            )
            .await
        });
        assert_eq!(drive_client(&mut client, "wes", "nope").await.unwrap(), 1);
        let len = client.read_u32().await.unwrap() as usize;
        let mut reason = vec![0u8; len];
        client.read_exact(&mut reason).await.unwrap();
        assert_eq!(reason, b"authentication failed");
        assert!(srv.await.unwrap().is_err());
    }

    #[tokio::test]
    async fn legacy_client_rejected() {
        let (mut client, mut server) = tokio::io::duplex(4096);
        let auth = dh_config();
        let srv = tokio::spawn(async move {
            run(
                &mut server,
                &auth,
                640,
                480,
                &PixelFormat::NATIVE,
                "test",
                BASE_CLIENT_MESSAGES,
            )
            .await
        });
        let mut v = [0u8; 12];
        client.read_exact(&mut v).await.unwrap();
        client.write_all(b"RFB 003.003\n").await.unwrap();
        assert_eq!(client.read_u32().await.unwrap(), 0);
        assert!(srv.await.unwrap().unwrap().is_none());
    }

    async fn srp_client(
        client: &mut tokio::io::DuplexStream,
        user: &str,
        pass: &str,
    ) -> Result<u32> {
        let mut v = [0u8; 12];
        client.read_exact(&mut v).await?;
        client.write_all(b"RFB 003.889\n").await?;
        let mut types = [0u8; 3];
        client.read_exact(&mut types).await?;
        assert_eq!(types, [2, 36, 30]);

        let step1 = BufWriter::default().s("").s(user).s("").o(&[]).finish();
        client.write_u8(SECURITY_SRP).await?;
        client.write_u32(step1.len() as u32).await?;
        client.write_all(&step1).await?;

        let len = client.read_u32().await? as usize;
        let mut buf = vec![0u8; len];
        client.read_exact(&mut buf).await?;
        let mut r = BufReader::new(&buf)?;
        assert_eq!(r.c()?, 0);
        assert_eq!(r.m()?, srp::modulus().to_bytes_be());
        assert_eq!(r.m()?, [2]);
        let salt = r.o()?.to_vec();
        let b_pub = BigUint::from_bytes_be(r.m()?);
        let iterations = r.q()? as u32;
        assert_eq!(r.s()?, srp::SERVER_OPTIONS);
        r.finish()?;

        let c = SrpClient::new();
        let dk = srp::derive_dk(pass.as_bytes(), &salt, iterations);
        let (m1, key) = c.respond(&salt, &dk, &b_pub);
        let step3 = BufWriter::default()
            .m(&c.public)
            .o(&m1)
            .s("mda=SHA-512")
            .o(&[7; 16])
            .finish();
        client.write_u32(step3.len() as u32).await?;
        client.write_all(&step3).await?;

        let len = client.read_u32().await? as usize;
        if len == 1 {
            return Ok(1);
        }
        let mut buf = vec![0u8; len];
        client.read_exact(&mut buf).await?;
        let mut r = BufReader::new(&buf)?;
        let m2 = r.o()?.to_vec();
        assert_eq!(r.o()?.len(), 16);
        r.s()?;
        r.u()?;
        r.finish()?;
        let mut pa = vec![0u8; srp::N_LEN];
        let a = c.public.to_bytes_be();
        pa[srp::N_LEN - a.len()..].copy_from_slice(&a);
        let mut h = sha2::Sha512::new();
        sha2::Digest::update(&mut h, &pa);
        sha2::Digest::update(&mut h, m1);
        sha2::Digest::update(&mut h, key);
        assert_eq!(m2, h.finalize().to_vec());
        Ok(client.read_u32().await?)
    }

    #[tokio::test]
    async fn srp_handshake_success() {
        let (mut client, mut server) = tokio::io::duplex(4096);
        let auth = both_config();
        let srv = tokio::spawn(async move {
            run(
                &mut server,
                &auth,
                640,
                480,
                &PixelFormat::NATIVE,
                "test",
                BASE_CLIENT_MESSAGES,
            )
            .await
        });
        assert_eq!(srp_client(&mut client, "wes", "pw").await.unwrap(), 0);
        client.write_u8(CLIENT_FLAG_APPLE).await.unwrap();
        let mut init = [0u8; 24 + 22 + 4];
        client.read_exact(&mut init).await.unwrap();
        let session = srv.await.unwrap().unwrap().unwrap();
        assert_eq!(session.username, "wes");
    }

    #[tokio::test]
    async fn srp_handshake_failures() {
        for (user, pass) in [("wes", "nope"), ("bob", "pw"), ("bob", "")] {
            let (mut client, mut server) = tokio::io::duplex(4096);
            let auth = both_config();
            let srv = tokio::spawn(async move {
                run(
                    &mut server,
                    &auth,
                    640,
                    480,
                    &PixelFormat::NATIVE,
                    "test",
                    BASE_CLIENT_MESSAGES,
                )
                .await
            });
            assert_eq!(srp_client(&mut client, user, pass).await.unwrap(), 1);
            assert!(srv.await.unwrap().is_err());
        }
    }

    #[tokio::test]
    async fn srp_rejects_public_value_congruent_to_zero() {
        let n = srp::modulus();
        let forged = [
            vec![],
            vec![0],
            n.to_bytes_be(),
            (&n * 2u32).to_bytes_be(),
            (&n * 3u32).to_bytes_be(),
        ];
        for a in forged {
            let (mut client, mut server) = tokio::io::duplex(4096);
            let auth = both_config();
            let srv = tokio::spawn(async move {
                run(
                    &mut server,
                    &auth,
                    640,
                    480,
                    &PixelFormat::NATIVE,
                    "test",
                    BASE_CLIENT_MESSAGES,
                )
                .await
            });
            client.read_exact(&mut [0u8; 12]).await.unwrap();
            client.write_all(b"RFB 003.889\n").await.unwrap();
            client.read_exact(&mut [0u8; 3]).await.unwrap();
            let step1 = BufWriter::default().s("").s("wes").s("").o(&[]).finish();
            client.write_u8(SECURITY_SRP).await.unwrap();
            client.write_u32(step1.len() as u32).await.unwrap();
            client.write_all(&step1).await.unwrap();
            let len = client.read_u32().await.unwrap() as usize;
            client.read_exact(&mut vec![0u8; len]).await.unwrap();
            let step3 = BufWriter::default()
                .m_bytes(&a)
                .o(&[0; 64])
                .s("mda=SHA-512")
                .o(&[7; 16])
                .finish();
            client.write_u32(step3.len() as u32).await.unwrap();
            client.write_all(&step3).await.unwrap();
            assert_eq!(client.read_u32().await.unwrap(), 1);
            let Err(err) = srv.await.unwrap() else {
                panic!("A = {a:02x?} accepted")
            };
            assert!(format!("{err:#}").contains("is 0 mod N"), "{err:#}");
        }
    }
}
