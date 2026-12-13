# Architecture

Ennyn-vnc lets the Mac's built-in Screen Sharing app control a Wayland desktop with nothing
installed on the Mac. It is one binary, `ennyn-vnc`, that runs inside the user's desktop
session and opens two listeners.

```
Mac                                   Linux (user session)
Screen Sharing ── vnc://localhost:N ─┐
                                     │ ssh -L N:localhost:5900 -p 5922
ssh ─────────────────────────────────┴──► SSH listener  [::]:5922
                                              │ direct-tcpip, loopback only
                                              ▼
                                          RFB listener  127.0.0.1:5900
                                              │
                              capture ◄───────┼───────► input, clipboard
                              (Hyprland)                (Hyprland)
```

## SSH listener (port 5922)

Built on `russh`. It exists so the product does not need openssh-server.

- Public-key login only. Keys come from `~/.config/ennyn-vnc/authorized_keys`.
- The only thing a session may do is open a `direct-tcpip` channel to the RFB port on
  `localhost`, `127.0.0.1` or `::1`. Shell, exec, subsystem, agent, X11, remote forwarding
  and every other forwarding target are refused.
- Key exchange offers post-quantum hybrids only (`mlkem768x25519-sha256` first). macOS's
  ssh puts `ecdh-sha2-nistp256` first in its own list and the client's order wins, so the
  only way the server can guarantee a post-quantum exchange is to offer nothing else
  (FINDINGS section 2). Host and user keys are still classical signatures.
- The host key is an Ed25519 key generated on first run at
  `~/.config/ennyn-vnc/ssh_host_ed25519_key`.

## RFB listener (127.0.0.1:5900)

Apple's RFB 3.889 dialect, from wayshare. It binds to loopback only; the SSH listener
connects to it over loopback TCP. Loopback TCP rather than an in-process pipe is deliberate:
it is the arrangement the Mac tests used, and it lets openssh-server on port 22 serve as an
alternative tunnel.

Login is security type 30 (Apple Diffie-Hellman, name and password). Screen Sharing rejects
"no authentication" in every form tested, so there is always a second prompt after SSH
(FINDINGS section 3). Type 36 (SRP) is in the code but not offered: the client prefers it
when present and it has never been completed against the real client. Type 2 is not
implemented.

The password is a dedicated Ennyn-vnc credential, set with `ennyn-vnc passwd` and stored as
an Argon2id hash in `~/.config/ennyn-vnc/passwd`. Type 30 delivers the plaintext password
to the server (encrypted with the DH key), which is what makes a hash usable.

## What comes from wayshare

Copied at commit `257791a4`, Apache-2.0, each file carrying an origin header (see `NOTICE`):

| Area | Files | Changed? |
|---|---|---|
| Protocol | `src/rfb/*` | `handshake.rs`, `session.rs` (below) |
| Input mapping | `src/input/{keyboard,kvk,keysym,pointer,evdev}.rs` | no |
| Input injection | `src/input/wayland.rs` | no |
| Clipboard | `src/clipboard/*` | no |
| Capture | `src/capture/*`, `src/encode.rs` (only `Rect`) | GL tile differ removed |
| Display messages | `src/display/{mod,apple}.rs` | compositor control removed; Wayland connection from the environment only |
| Misc | `src/source.rs`, `src/auth.rs`, `src/cursor.rs` | RDP authenticator removed |

Not copied: RDP, the high-performance media path (HEVC/H.264 encoders, RTP, audio), mDNS,
display reconfiguration and wayshare's setup and service commands. `rfb/media.rs` and
`display/apple.rs` remain because `session.rs` refers to them; messages 18, 28 and 29 are
never advertised, so the client never sends them.

## What changed because of the Mac findings

| Finding | Change |
|---|---|
| Every login is two connections; the first idles through the credential prompt (714 s in one log) and closes without a selection byte. Port checks add empty connections. | `handshake::authenticate` returns quietly for these. A new connection has 10 s to send its version, then may idle up to 15 minutes before choosing a type; at most 8 such connections are kept, the oldest closed first. The 30 s login limit starts at the selection byte. Password checks run off the async workers, two at a time, with a 1 s delay after a failure. |
| The frame source was created at connect. | It is created after login, so idle connections do not each start a capture. |
| Clipboard uses messages 21 and 31. | Advertised whenever a clipboard backend is configured. |
| Dead keys arrive as keysym 0 plus key code, then the composed character plus the base key code; key-up keysyms can differ from key-down. | wayshare already replays by Mac key code when one is present, which handles both. It follows that the Linux layout must match the Mac's; it is set in the config because the client does not send message 26 unprompted. |
| Not in the findings; found in the first live session: when told the Linux clipboard changed, the client asks for it with message 11 flagged 1, and discards a reply that carries data. | A request flagged 1 gets the offered types only (message 31 flagged 1, empty data). The client asks again with flags 0 when something on the Mac pastes, and gets the data then. wayshare sends the data at once. |
| Not in the findings: Screen Sharing hides the Mac's cursor over the picture, and Hyprland does not paint its own into captures. | The server sends a cursor image. |
| ClientInit flags `0xc1`; encodings 1011, 1002, 1107, 1109; message 10. | Tolerated and ignored, as in wayshare. Covered by replay tests. |
| A Bonjour `_rfb._tcp` record makes Finder connect straight to the advertised port. | No Bonjour advertisement: the RFB port is loopback-only by design. |

## Backends (Hyprland)

All three use Wayland protocols directly; no portal or PipeWire is involved.

- Capture: `ext-image-copy-capture-v1`, falling back to `wlr-screencopy`, read back to CPU
  memory (through `wl_shm` when the GPU buffer cannot be mapped, as on the development
  machine). One output is shared: the configured one, else the only one, else the focused
  one when the server starts. Hyprland does not paint its cursor into the capture and Screen Sharing
  hides the Mac's own cursor over the picture, so the server sends the cursor theme's
  arrow as a cursor image (`src/cursor.rs`) and the viewer draws it at the pointer.
- Input: `zwp_virtual_keyboard_v1` and `zwlr_virtual_pointer_v1`.
- Clipboard: `ext_data_control_v1`.

## New code

| File | Purpose |
|---|---|
| `src/main.rs` | `serve`, `passwd`, `launcher`, `check` |
| `src/ssh.rs` | the SSH listener and its forward policy |
| `src/passwd.rs` | the Argon2id password file |
| `src/config.rs` | `config.toml` and file locations |
| `src/backend.rs` | monitor choice (Hyprland's request socket) and backend factories |
| `src/launcher.rs` | the Mac `.command` script |

## Tests

`src/replay_tests.rs` replays the recorded client bytes in
`tests/fixtures/macos-findings/logs` through the parser, the handshake and a full session.
`src/tunnel_tests.rs` drives the SSH listener with the system `ssh` client. See
[TESTING.md](TESTING.md) for what is and is not verified.
`tests/fixtures/macos-findings/FINDINGS.md` is the source of truth for client behaviour.
