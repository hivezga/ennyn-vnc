//! Replays the client bytes recorded from Screen Sharing 6.1 on macOS 26.7.2
//! (`tests/fixtures/macos-findings/logs`) through the parser, the handshake and a full session.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::auth::StaticPassword;
use crate::clipboard::{MemoryBackend, pack};
use crate::input::pointer::{Axis, AxisSource, PointerConfig, PointerEngine, PtrAction};
use crate::input::{self, InputSink, ScrollEvent};
use crate::rfb::dh::{ecb_encrypt, tests::client_respond};
use crate::rfb::handshake::{self, AuthConfig, PROMPT_TIMEOUT};
use crate::rfb::messages::{self, ClientMessage};
use crate::rfb::{Config, session};

const LOGS: &[&str] = &[
    "local-direct-dh-only",
    "local-direct-dh-only-pass2",
    "local-direct-none-only",
    "local-direct-none-only-008",
    "local-direct-none-only-888",
    "local-direct-pref-all",
    "local-direct-pref-all-888",
    "local-direct-vncauth-only",
    "local-direct-vncauth-only-assume",
    "local-direct-vncauth-plus-none",
    "tunnel-dh-only",
    "tunnel-selftest",
];

fn load(name: &str) -> Vec<Value> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/macos-findings/logs")
        .join(format!("{name}.jsonl"));
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// Client messages of a log, in order. Redacted clipboard payloads are left out.
fn client_msgs(name: &str) -> Vec<Value> {
    load(name)
        .into_iter()
        .filter(|e| e["event"] == "msg" && e["redacted"] != true)
        .collect()
}

fn unhex(s: &str) -> Vec<u8> {
    assert!(s.len().is_multiple_of(2), "odd hex: {s}");
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap_or_else(|_| panic!("bad hex: {s}")))
        .collect()
}

fn hexnum(v: &Value) -> u32 {
    u32::from_str_radix(v.as_str().unwrap().trim_start_matches("0x"), 16).unwrap()
}

fn num(v: &Value) -> i64 {
    v.as_i64().unwrap_or_else(|| panic!("not a number: {v}"))
}

#[derive(Debug, PartialEq, Eq, Clone)]
enum Input {
    Key {
        down: bool,
        keysym: u32,
        kvk: Option<u16>,
    },
    Pointer {
        x: i32,
        y: i32,
        buttons: u8,
    },
}

#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Vec<Input>>>);

impl InputSink for Recorder {
    fn key(&mut self, down: bool, keysym: u32, kvk: Option<u16>) -> Result<()> {
        self.0
            .lock()
            .unwrap()
            .push(Input::Key { down, keysym, kvk });
        Ok(())
    }
    fn pointer(&mut self, x: i32, y: i32, buttons: u8) -> Result<()> {
        self.0
            .lock()
            .unwrap()
            .push(Input::Pointer { x, y, buttons });
        Ok(())
    }
    fn scroll(&mut self, _: &ScrollEvent) -> Result<()> {
        Ok(())
    }
    fn set_extent(&mut self, _: u32, _: u32) {}
    fn set_input_source(&mut self, _: &str) -> Result<()> {
        Ok(())
    }
    fn release_all(&mut self) -> Result<()> {
        Ok(())
    }
}

/// What the probe decoded for an input message, in the form the sink should receive it.
/// `None` for a selftest block the probe could not decrypt.
fn expected_input(e: &Value) -> Option<Input> {
    match num(&e["type"]) {
        4 => Some(Input::Key {
            down: e["down"].as_bool().unwrap(),
            keysym: hexnum(&e["keysym"]),
            kvk: None,
        }),
        5 => Some(Input::Pointer {
            x: num(&e["x"]) as i32,
            y: num(&e["y"]) as i32,
            buttons: num(&e["buttons"]) as u8,
        }),
        16 if e.get("key_down").is_some() => Some(Input::Key {
            down: e["key_down"].as_bool().unwrap(),
            keysym: hexnum(&e["keysym"]),
            kvk: e["kvk_valid_flag"]
                .as_bool()
                .unwrap()
                .then(|| hexnum(&e["kvk"]) as u16),
        }),
        16 => Some(Input::Pointer {
            x: num(&e["x"]) as i32,
            y: num(&e["y"]) as i32,
            buttons: num(&e["buttons"]) as u8,
        }),
        _ => None,
    }
}

/// The plaintext 16-byte block of a logged message 16.
fn plain_block(e: &Value) -> [u8; 16] {
    let hex = e
        .get("block_plain")
        .or_else(|| e.get("block_encrypted"))
        .and_then(Value::as_str)
        .unwrap();
    unhex(hex).try_into().unwrap()
}

#[tokio::test]
async fn every_logged_client_message_parses() {
    let mut seen = std::collections::BTreeMap::<i64, usize>::new();
    for log in LOGS {
        for e in client_msgs(log) {
            let raw = unhex(e["raw"].as_str().unwrap());
            let ty = num(&e["type"]);
            let mut r = raw.as_slice();
            let msg = messages::read(&mut r)
                .await
                .unwrap_or_else(|err| panic!("{log} t={}: {err:#}", e["t"]));
            assert!(r.is_empty(), "{log} t={}: {} bytes left", e["t"], r.len());
            *seen.entry(ty).or_default() += 1;
            let ctx = format!("{log} t={} {msg:?}", e["t"]);
            match msg {
                ClientMessage::SetPixelFormat(_) => assert_eq!(ty, 0, "{ctx}"),
                ClientMessage::SetEncodings(list) => {
                    let want: Vec<i32> = e["encodings"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|v| num(v) as i32)
                        .collect();
                    assert_eq!(list, want, "{ctx}");
                }
                ClientMessage::FramebufferUpdateRequest {
                    incremental,
                    x,
                    y,
                    w,
                    h,
                } => {
                    assert_eq!(incremental, e["incremental"].as_bool().unwrap(), "{ctx}");
                    let want = ["x", "y", "w", "h"].map(|k| num(&e[k]) as u16);
                    assert_eq!([x, y, w, h], want, "{ctx}");
                }
                ClientMessage::KeyEvent { down, keysym } => assert_eq!(
                    Some(Input::Key {
                        down,
                        keysym,
                        kvk: None
                    }),
                    expected_input(&e),
                    "{ctx}"
                ),
                ClientMessage::PointerEvent { buttons, x, y } => assert_eq!(
                    Some(Input::Pointer {
                        x: x as i32,
                        y: y as i32,
                        buttons
                    }),
                    expected_input(&e),
                    "{ctx}"
                ),
                ClientMessage::EncryptedEvent { flags, block } => {
                    assert_eq!(i64::from(flags), num(&e["flags"]), "{ctx}");
                    assert_eq!(
                        block.to_vec(),
                        unhex(e["block_encrypted"].as_str().unwrap())
                    );
                    let rec = Recorder::default();
                    input::apply_block(&mut rec.clone(), flags, &plain_block(&e), false).unwrap();
                    assert_eq!(
                        rec.0.lock().unwrap().first().cloned(),
                        expected_input(&e),
                        "{ctx}"
                    );
                }
                ClientMessage::AutoFramebufferUpdate { value, .. } => {
                    assert_eq!(i64::from(value), num(&e["value"]), "{ctx}")
                }
                ClientMessage::ViewerInfo(v) => {
                    let bits: Vec<u8> = e["feature_bits"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|b| num(b) as u8)
                        .collect();
                    assert_eq!(v.feature_bits(), bits, "{ctx}");
                    assert_eq!(v.app_version[0], 6, "{ctx}");
                }
                ClientMessage::AutoPasteboard { cmd } => {
                    assert_eq!(i64::from(cmd), num(&e["cmd"]), "{ctx}")
                }
                ClientMessage::ClipboardSend {
                    flags,
                    uncompressed_len,
                    data,
                    ..
                } => {
                    assert_eq!(i64::from(flags), num(&e["flags"]), "{ctx}");
                    assert_eq!(i64::from(uncompressed_len), num(&e["uncompressed_len"]));
                    assert_eq!(data.len() as i64, num(&e["compressed_len"]), "{ctx}");
                    // The stream is sync-flushed and never terminated.
                    let plain = pack::decompress(&data, uncompressed_len as usize).unwrap();
                    assert_eq!(plain.len(), uncompressed_len as usize, "{ctx}");
                    let items = pack::unpack(&plain).unwrap();
                    assert!(items.iter().any(|i| !i.is_empty()), "{ctx}");
                }
                ClientMessage::SetKeyboardInputSource(_) => assert_eq!(ty, 26, "{ctx}"),
                ClientMessage::Ignored { kind, .. } => assert_eq!(kind, 10, "{ctx}"),
                other => panic!("{log}: unexpected {other:?}"),
            }
        }
    }
    // The logs must actually have exercised these, or the test proves nothing.
    for ty in [0, 2, 3, 4, 5, 9, 10, 16, 21, 31, 33] {
        assert!(
            seen.contains_key(&ty),
            "no message {ty} in the logs: {seen:?}"
        );
    }
}

fn dh_auth() -> AuthConfig {
    AuthConfig {
        dh: Some(Arc::new(StaticPassword::new("ennyn-test", "pw"))),
        srp: None,
    }
}

/// The version line the client sent: on its first connection (the one that idles during
/// the prompt) or its last (the one that logs in). Connection numbers vary between logs
/// because the launcher's port checks come first in the tunnel runs.
fn version_bytes(log: &str, last: bool) -> Vec<u8> {
    let all: Vec<Vec<u8>> = load(log)
        .iter()
        .filter(|e| e["event"] == "client_version")
        .map(|e| unhex(e["raw"].as_str().unwrap()))
        .collect();
    let pick = if last { all.last() } else { all.first() };
    pick.unwrap_or_else(|| panic!("{log}: no client version"))
        .clone()
}

/// Screen Sharing's first connection: version, then nothing, then close while the
/// credential prompt is up. Not an error.
#[tokio::test]
async fn prompt_connection_ends_quietly() {
    for log in [
        "local-direct-dh-only",
        "tunnel-dh-only",
        "local-direct-pref-all",
    ] {
        let (mut client, mut server) = tokio::io::duplex(4096);
        let auth = dh_auth();
        let srv = tokio::spawn(async move { handshake::authenticate(&mut server, &auth).await });
        let mut hello = [0u8; 12];
        client.read_exact(&mut hello).await.unwrap();
        client.write_all(&version_bytes(log, false)).await.unwrap();
        let mut offer = [0u8; 2];
        client.read_exact(&mut offer).await.unwrap();
        assert_eq!(offer, [1, 30]);
        drop(client);
        assert!(srv.await.unwrap().unwrap().is_none(), "{log}");
    }
}

/// The launcher's `nc -z` checks: open and close with no bytes.
#[tokio::test]
async fn port_check_ends_quietly() {
    let (client, mut server) = tokio::io::duplex(4096);
    drop(client);
    assert!(
        handshake::authenticate(&mut server, &dh_auth())
            .await
            .unwrap()
            .is_none()
    );
}

/// The prompt connection in the DH log idled for 714 s. It must survive that, and a
/// connection that never chooses must still end.
#[tokio::test(start_paused = true)]
async fn prompt_connection_may_idle_for_minutes() {
    let (mut client, mut server) = tokio::io::duplex(4096);
    let auth = dh_auth();
    let srv = tokio::spawn(async move { handshake::authenticate(&mut server, &auth).await });
    let mut hello = [0u8; 12];
    client.read_exact(&mut hello).await.unwrap();
    client.write_all(b"RFB 003.889\n").await.unwrap();
    let mut offer = [0u8; 2];
    client.read_exact(&mut offer).await.unwrap();
    tokio::time::sleep(Duration::from_secs(714)).await;
    assert!(!srv.is_finished(), "dropped while the prompt was still up");
    tokio::time::sleep(PROMPT_TIMEOUT).await;
    assert!(srv.await.unwrap().unwrap().is_none());
}

/// Logs in as the real client does (version from the log, type 30, ClientInit 0xc1) and
/// returns the stream after ServerInit plus the session key.
async fn login(addr: std::net::SocketAddr, log: &str) -> (TcpStream, [u8; 16]) {
    login_as(addr, log, "ennyn-test", "pw").await
}

async fn login_as(
    addr: std::net::SocketAddr,
    log: &str,
    user: &str,
    password: &str,
) -> (TcpStream, [u8; 16]) {
    let mut c = TcpStream::connect(addr).await.unwrap();
    let mut hello = [0u8; 12];
    c.read_exact(&mut hello).await.unwrap();
    c.write_all(&version_bytes(log, true)).await.unwrap();
    let mut offer = [0u8; 2];
    c.read_exact(&mut offer).await.unwrap();
    assert_eq!(offer, [1, 30]);
    c.write_u8(30).await.unwrap();
    let g = c.read_u16().await.unwrap();
    let len = c.read_u16().await.unwrap() as usize;
    let (mut p, mut y) = (vec![0u8; len], vec![0u8; len]);
    c.read_exact(&mut p).await.unwrap();
    c.read_exact(&mut y).await.unwrap();
    let (msg, key) = client_respond(g, &p, &y, user, password);
    c.write_all(&msg).await.unwrap();
    assert_eq!(c.read_u32().await.unwrap(), 0, "security result");
    c.write_u8(0xc1).await.unwrap();
    let mut init = [0u8; 24];
    c.read_exact(&mut init).await.unwrap();
    let mut name = vec![0u8; u32::from_be_bytes(init[20..24].try_into().unwrap()) as usize];
    c.read_exact(&mut name).await.unwrap();
    (c, key)
}

/// Replays a whole logged DH session against the real session loop: the opening sequence
/// byte for byte, and every message 16 re-encrypted under this run's session key (the
/// logged key is not in the fixture). Checks the input sink sees what the Mac sent.
async fn replay_dh_session(log: &'static str) {
    let recorder = Recorder::default();
    let sink = recorder.clone();
    let mut cfg = Config::new("ennyn-test", 1920, 1080, dh_auth());
    cfg.input = Some(Arc::new(move |_, _| {
        Ok(Box::new(sink.clone()) as Box<dyn InputSink>)
    }));
    cfg.clipboard_backend = Some(Arc::new(MemoryBackend::default()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        session::run(stream, Arc::new(cfg), 1).await
    });

    let (client, key) = login(addr, log).await;
    let (mut rd, mut wr) = client.into_split();
    // Count the server's bytes so its writes never block and we know frames were sent.
    let drain = tokio::spawn(async move {
        let (mut buf, mut total) = (vec![0u8; 1 << 16], 0usize);
        while let Ok(n @ 1..) = rd.read(&mut buf).await {
            total += n;
        }
        total
    });

    let mut want = Vec::new();
    for e in client_msgs(log) {
        if num(&e["type"]) == 16 {
            let mut block = plain_block(&e);
            ecb_encrypt(&key, &mut block);
            wr.write_all(&[16, num(&e["flags"]) as u8]).await.unwrap();
            wr.write_all(&block).await.unwrap();
            want.push(expected_input(&e).unwrap());
        } else {
            wr.write_all(&unhex(e["raw"].as_str().unwrap()))
                .await
                .unwrap();
        }
    }
    assert!(!want.is_empty());
    // Let the session reach the end of the input and send at least one frame.
    for _ in 0..500 {
        if recorder.0.lock().unwrap().len() >= want.len() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    drop(wr);
    let ended = tokio::time::timeout(Duration::from_secs(20), server).await;
    let got = recorder.0.lock().unwrap().clone();
    assert_eq!(got.len(), want.len(), "{log}: session ended with {ended:?}");
    for (i, (g, w)) in got.iter().zip(&want).enumerate() {
        assert_eq!(g, w, "{log}: input event {i}");
    }
    let sent = drain.await.unwrap();
    assert!(
        // One zlib-compressed 1920x1080 test-pattern frame is well over this.
        sent > 100_000,
        "{log}: only {sent} bytes from the server"
    );
}

#[tokio::test]
async fn dh_session_replays_first_input_pass() {
    replay_dh_session("local-direct-dh-only").await;
}

#[tokio::test]
async fn dh_session_replays_second_input_pass() {
    replay_dh_session("local-direct-dh-only-pass2").await;
}

#[tokio::test]
async fn dh_session_replays_tunnel_login() {
    // No input was typed through the tunnel; this covers the opening sequence only.
    let log = "tunnel-dh-only";
    let cfg = Config::new("ennyn-test", 1920, 1080, dh_auth());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        session::run(stream, Arc::new(cfg), 1).await
    });
    let (mut c, _) = login(addr, log).await;
    for e in client_msgs(log) {
        c.write_all(&unhex(e["raw"].as_str().unwrap()))
            .await
            .unwrap();
    }
    // FramebufferUpdate header for the requested full frame.
    let mut head = [0u8; 4];
    tokio::time::timeout(Duration::from_secs(10), c.read_exact(&mut head))
        .await
        .expect("no framebuffer update")
        .unwrap();
    assert_eq!(head[0], 0, "expected FramebufferUpdate, got {head:02x?}");
    drop(c);
    let _ = tokio::time::timeout(Duration::from_secs(10), server).await;
}

/// Message 23 as Screen Sharing 6.1 sent it on 2026-12-28 to a probe that advertised it
/// (security type 2), each with what the pointer engine should make of it.
const TRACKPAD: &[(&str, &str, &[PtrAction])] = &[
    (
        "smooth scroll without a phase",
        "170000360001000b0000fff4000000000000fff400000000000000000000ffffff88000000000000000000000000000000000000000203b5026c",
        &[
            PtrAction::AxisSource(AxisSource::Finger),
            PtrAction::Axis {
                axis: Axis::Vertical,
                value: 120.0,
            },
            PtrAction::Frame,
        ],
    ),
    (
        "fingers resting",
        "170000360001000b00000000000000000000000000000000000000000000000000000000000000000080000000000000000000000006015b01a7",
        &[],
    ),
    (
        // Sent alongside the scroll events for the same movement.
        "gesture scroll",
        "1700002000010008800000008000000000000000000000010000008000000000015b01a7",
        &[],
    ),
    (
        "fingers moving",
        "170000360001000b0000ffff000000000000ffff4ccc0000000000000002fffffffd0000000000000002000000000000000000000006015b01a7",
        &[
            PtrAction::AxisSource(AxisSource::Finger),
            PtrAction::Axis {
                axis: Axis::Vertical,
                value: 3.0,
            },
            PtrAction::Axis {
                axis: Axis::Horizontal,
                value: -2.0,
            },
            PtrAction::Frame,
        ],
    ),
    (
        "fingers lifted",
        "170000360001000b00000000000000000000000000000000000000000000000000000000000000000004000000000000000000000006015b01a7",
        &[
            PtrAction::AxisSource(AxisSource::Finger),
            PtrAction::AxisStop(Axis::Vertical),
            PtrAction::AxisStop(Axis::Horizontal),
            PtrAction::Frame,
        ],
    ),
    (
        "momentum",
        "170000360001000b0001ffff000000010000fffe4ccc000000000000000affffffee0000000000000000000000020000000000000006015b01a7",
        &[],
    ),
];

/// Runs scroll events through the real pointer engine and keeps its output.
#[derive(Clone)]
struct ScrollRecorder(Arc<Mutex<(PointerEngine, Vec<PtrAction>)>>);

impl InputSink for ScrollRecorder {
    fn key(&mut self, _: bool, keysym: u32, _: Option<u16>) -> Result<()> {
        panic!("unexpected key {keysym:#x}")
    }
    fn pointer(&mut self, x: i32, y: i32, buttons: u8) -> Result<()> {
        let mut s = self.0.lock().unwrap();
        let actions = s.0.pointer(x, y, buttons);
        s.1.extend(actions);
        Ok(())
    }
    fn scroll(&mut self, ev: &ScrollEvent) -> Result<()> {
        let mut s = self.0.lock().unwrap();
        let actions = s.0.scroll(ev);
        s.1.extend(actions);
        Ok(())
    }
    fn set_extent(&mut self, _: u32, _: u32) {}
    fn set_input_source(&mut self, _: &str) -> Result<()> {
        Ok(())
    }
    fn release_all(&mut self) -> Result<()> {
        Ok(())
    }
}

/// Recorded trackpad messages, sent back to back through a logged-in session.
#[tokio::test]
async fn trackpad_scrolling_reaches_the_pointer_engine() {
    let engine = PointerEngine::new(PointerConfig::default(), 1920, 1080);
    let recorder = ScrollRecorder(Arc::new(Mutex::new((engine, Vec::new()))));
    let sink = recorder.clone();
    let mut cfg = Config::new("ennyn-test", 1920, 1080, dh_auth());
    cfg.input = Some(Arc::new(move |_, _| {
        Ok(Box::new(sink.clone()) as Box<dyn InputSink>)
    }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        session::run(stream, Arc::new(cfg), 1).await
    });
    let (mut c, _) = login(addr, "local-direct-dh-only").await;

    let mut want = Vec::new();
    let mut bytes = Vec::new();
    for (_, raw, actions) in TRACKPAD {
        bytes.extend(unhex(raw));
        want.extend_from_slice(actions);
    }
    // A pointer event last: it arrives only if every message before it was read in full.
    bytes.extend([5, 0, 0, 10, 0, 20]);
    want.extend([
        PtrAction::Motion {
            x: 10,
            y: 20,
            width: 1920,
            height: 1080,
        },
        PtrAction::Frame,
    ]);
    c.write_all(&bytes).await.unwrap();
    for _ in 0..500 {
        if recorder.0.lock().unwrap().1.len() >= want.len() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    drop(c);
    let ended = tokio::time::timeout(Duration::from_secs(20), server).await;
    let got = recorder.0.lock().unwrap().1.clone();
    assert_eq!(got, want, "session ended with {ended:?}");
}

/// The same messages one at a time, so a failure names the message.
#[tokio::test]
async fn each_trackpad_message_decodes() {
    for (what, raw, want) in TRACKPAD {
        let raw = unhex(raw);
        let mut r = raw.as_slice();
        let msg = messages::read(&mut r).await.unwrap();
        assert!(r.is_empty(), "{what}: {} bytes left", r.len());
        let ClientMessage::EventMessage2 { hdr_flags, body } = msg else {
            panic!("{what}: {msg:?}");
        };
        let mut engine = PointerEngine::new(PointerConfig::default(), 1920, 1080);
        let got = match input::Event2::parse(hdr_flags, &body).unwrap() {
            input::Event2::Scroll(ev) => engine.scroll(&ev),
            _ => vec![],
        };
        assert_eq!(got.as_slice(), *want, "{what}");
    }
}

/// A message-16 block for a key: keysym, and the Mac key code when `kvk` is set.
fn key_block(down: bool, keysym: u32, kvk: Option<u16>) -> (u8, [u8; 16]) {
    let mut b = [0u8; 16];
    b[0] = 0xff;
    b[1] = u8::from(down);
    b[2..6].copy_from_slice(&keysym.to_be_bytes());
    if let Some(k) = kvk {
        b[14..16].copy_from_slice(&k.to_be_bytes());
    }
    (if kvk.is_some() { 3 } else { 0 }, b)
}

/// A message-16 block for the pointer.
fn pointer_block(x: i16, y: i16, buttons: u8) -> (u8, [u8; 16]) {
    let mut b = [0u8; 16];
    b[10] = 0xff;
    b[11] = buttons;
    b[12..14].copy_from_slice(&x.to_be_bytes());
    b[14..16].copy_from_slice(&y.to_be_bytes());
    (0, b)
}

/// Drives a running server the way the Mac does, for checking a desktop backend by hand:
///
/// ENNYN_LIVE=127.0.0.1:5900 ENNYN_LIVE_USER=name ENNYN_LIVE_PASS=pw \
///   cargo test live_server -- --ignored --nocapture
///
/// Logs in, replays the Mac's opening messages, clicks at ENNYN_LIVE_CLICK (`x,y`, default
/// the middle of a 1280x800 screen) and types ENNYN_LIVE_TEXT (default `Hola ñ`) as
/// keysyms, then a Return by Mac key code; ENNYN_LIVE_REPLAY=1 types the recorded session's
/// key events instead of the text, and ENNYN_LIVE_INPUT=0 sends no input at all.
/// Fails unless frames arrive.
#[tokio::test]
#[ignore = "needs a running server"]
async fn live_server() {
    let addr = std::env::var("ENNYN_LIVE")
        .expect("ENNYN_LIVE")
        .parse()
        .unwrap();
    let user = std::env::var("ENNYN_LIVE_USER").expect("ENNYN_LIVE_USER");
    let pass = std::env::var("ENNYN_LIVE_PASS").expect("ENNYN_LIVE_PASS");
    let (cx, cy) = std::env::var("ENNYN_LIVE_CLICK")
        .ok()
        .and_then(|v| {
            let (x, y) = v.split_once(',')?;
            Some((x.parse::<i16>().ok()?, y.parse::<i16>().ok()?))
        })
        .unwrap_or((640, 400));
    let text = std::env::var("ENNYN_LIVE_TEXT").unwrap_or_else(|_| "Hola ñ".into());
    let log = "local-direct-dh-only";
    let (client, key) = login_as(addr, log, &user, &pass).await;
    let (mut rd, mut wr) = client.into_split();
    let drain = tokio::spawn(async move {
        let (mut buf, mut total) = (vec![0u8; 1 << 16], 0usize);
        while let Ok(n @ 1..) = rd.read(&mut buf).await {
            total += n;
        }
        total
    });
    // The opening sequence, without the logged session's own input.
    for e in client_msgs(log) {
        if num(&e["type"]) != 16 {
            wr.write_all(&unhex(e["raw"].as_str().unwrap()))
                .await
                .unwrap();
        }
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    let input = std::env::var("ENNYN_LIVE_INPUT").map_or(true, |v| v != "0");
    let mut events = vec![
        pointer_block(cx, cy, 0),
        pointer_block(cx, cy, 1),
        pointer_block(cx, cy, 0),
    ];
    if !input {
        events.clear();
    }
    let replay = std::env::var_os("ENNYN_LIVE_REPLAY").is_some();
    if replay && input {
        // The recorded session's own key events, exactly as the Mac sent them.
        for e in client_msgs(log) {
            // Without ⌘ (kVK 0x37, 0x36), Tab (0x30) and V (0x09): the recording switched
            // windows and pasted, which would leave the app under test.
            if num(&e["type"]) == 16
                && e.get("key_down").is_some()
                && ![0x37, 0x36, 0x30, 0x09].contains(&hexnum(&e["kvk"]))
            {
                events.push((num(&e["flags"]) as u8, plain_block(&e)));
            }
        }
    }
    for c in text.chars().filter(|_| input && !replay) {
        let sym = c as u32;
        events.push(key_block(true, sym, None));
        events.push(key_block(false, sym, None));
    }
    // Return, by key code (kVK_Return 0x24) as the Mac sends it.
    if input {
        events.push(key_block(true, 0xff0d, Some(0x24)));
        events.push(key_block(false, 0xff0d, Some(0x24)));
    }
    for (flags, mut block) in events {
        ecb_encrypt(&key, &mut block);
        wr.write_all(&[16, flags]).await.unwrap();
        wr.write_all(&block).await.unwrap();
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    drop(wr);
    let sent = tokio::time::timeout(Duration::from_secs(20), drain)
        .await
        .expect("server kept the connection open")
        .unwrap();
    eprintln!("server sent {sent} bytes");
    // A plain screen (a headless compositor with one terminal) compresses to ~25 KB.
    assert!(sent > 10_000, "only {sent} bytes from the server");
}

/// The clipboard half of `live_server`: sends ENNYN_LIVE_COPY (default `from mac`) as the
/// Mac's pasteboard, clicks at ENNYN_LIVE_CLICK and presses Control-Shift-V (a terminal's
/// paste), then asks for the desktop's clipboard the way Screen Sharing 6.1 does (types,
/// then data), after ENNYN_LIVE_PAUSE seconds for copying something on the desktop, or
/// after Control-A, Control-C in the app under the click when ENNYN_LIVE_SELECT_COPY is set.
/// With ENNYN_LIVE_PROMISE_PASTE set it instead pastes (Control-V) while the Mac's pasteboard
/// is only promised, and sends the data after that, as the Mac does when asked.
/// Check the result on the desktop and in the server log.
#[tokio::test]
#[ignore = "needs a running server"]
async fn live_clipboard() {
    let addr = std::env::var("ENNYN_LIVE")
        .expect("ENNYN_LIVE")
        .parse()
        .unwrap();
    let user = std::env::var("ENNYN_LIVE_USER").expect("ENNYN_LIVE_USER");
    let pass = std::env::var("ENNYN_LIVE_PASS").expect("ENNYN_LIVE_PASS");
    let (cx, cy) = std::env::var("ENNYN_LIVE_CLICK")
        .ok()
        .and_then(|v| {
            let (x, y) = v.split_once(',')?;
            Some((x.parse::<i16>().ok()?, y.parse::<i16>().ok()?))
        })
        .unwrap_or((640, 400));
    let copy = std::env::var("ENNYN_LIVE_COPY").unwrap_or_else(|_| "from mac".into());
    let log = "local-direct-dh-only";
    let (client, key) = login_as(addr, log, &user, &pass).await;
    let (mut rd, mut wr) = client.into_split();
    let drain = tokio::spawn(async move {
        let (mut buf, mut total) = (vec![0u8; 1 << 16], 0usize);
        while let Ok(n @ 1..) = rd.read(&mut buf).await {
            total += n;
        }
        total
    });
    for e in client_msgs(log) {
        if num(&e["type"]) != 16 {
            wr.write_all(&unhex(e["raw"].as_str().unwrap()))
                .await
                .unwrap();
        }
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    if std::env::var_os("ENNYN_LIVE_PROMISE_PASTE").is_some() {
        // The opening promised the Mac's pasteboard without data. Paste it in the app under
        // the click (Control-V), and send the data only then, as the Mac does on request.
        let mut events = [
            pointer_block(cx, cy, 0),
            pointer_block(cx, cy, 1),
            pointer_block(cx, cy, 0),
            key_block(true, 0xffe3, Some(0x3b)),
            key_block(true, u32::from('v'), Some(0x09)),
            key_block(false, u32::from('v'), Some(0x09)),
            key_block(false, 0xffe3, Some(0x3b)),
        ];
        for (flags, block) in events.iter_mut() {
            ecb_encrypt(&key, block);
            wr.write_all(&[16, *flags]).await.unwrap();
            wr.write_all(block).await.unwrap();
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        let mut send = crate::clipboard::proto::server_clipboard_data(
            0,
            &crate::clipboard::ClipContent::text(&copy),
        );
        send[2] = 0;
        wr.write_all(&send).await.unwrap();
        tokio::time::sleep(Duration::from_secs(2)).await;
        drop(wr);
        let _ = tokio::time::timeout(Duration::from_secs(20), drain).await;
        return;
    }
    // Time to copy something on the desktop: the Mac's promise above replaced its clipboard.
    let pause: u64 = std::env::var("ENNYN_LIVE_PAUSE")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    tokio::time::sleep(Duration::from_secs(pause)).await;
    if std::env::var_os("ENNYN_LIVE_SELECT_COPY").is_some() {
        // Copy in the app under the click: Control-A, Control-C (kVK 0x3b, 0x00, 0x08).
        let mut events = vec![
            pointer_block(cx, cy, 0),
            pointer_block(cx, cy, 1),
            pointer_block(cx, cy, 0),
        ];
        for (sym, kvk) in [(u32::from('a'), 0x00), (u32::from('c'), 0x08)] {
            events.push(key_block(true, 0xffe3, Some(0x3b)));
            events.push(key_block(true, sym, Some(kvk)));
            events.push(key_block(false, sym, Some(kvk)));
            events.push(key_block(false, 0xffe3, Some(0x3b)));
        }
        for (flags, mut block) in events {
            ecb_encrypt(&key, &mut block);
            wr.write_all(&[16, flags]).await.unwrap();
            wr.write_all(&block).await.unwrap();
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    // Linux to Mac: the types, then the data.
    wr.write_all(&[11, 1, 0, 0, 0, 0, 0, 76]).await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    wr.write_all(&[11, 0, 0, 0, 0, 0, 0, 0]).await.unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    // Mac to Linux: the pasteboard's data, then paste it into a terminal.
    let mut send = crate::clipboard::proto::server_clipboard_data(
        0,
        &crate::clipboard::ClipContent::text(&copy),
    );
    send[2] = 0;
    wr.write_all(&send).await.unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    let mut events = vec![
        pointer_block(cx, cy, 0),
        pointer_block(cx, cy, 1),
        pointer_block(cx, cy, 0),
    ];
    // kVK_Control 0x3b, kVK_Shift 0x38, kVK_ANSI_V 0x09, kVK_Return 0x24.
    for (sym, kvk) in [(0xffe3, 0x3b), (0xffe1, 0x38), (u32::from('V'), 0x09)] {
        events.push(key_block(true, sym, Some(kvk)));
    }
    for (sym, kvk) in [(u32::from('V'), 0x09), (0xffe1, 0x38), (0xffe3, 0x3b)] {
        events.push(key_block(false, sym, Some(kvk)));
    }
    events.push(key_block(true, 0xff0d, Some(0x24)));
    events.push(key_block(false, 0xff0d, Some(0x24)));
    for (flags, mut block) in events {
        ecb_encrypt(&key, &mut block);
        wr.write_all(&[16, flags]).await.unwrap();
        wr.write_all(&block).await.unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    drop(wr);
    let sent = tokio::time::timeout(Duration::from_secs(20), drain)
        .await
        .expect("server kept the connection open")
        .unwrap();
    eprintln!("server sent {sent} bytes");
}
