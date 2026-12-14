# Testing

## Automated

```sh
cargo test
cargo clippy --all-targets
```

| Tests | What they prove |
|---|---|
| `replay_tests` | Every client message recorded from Screen Sharing 6.1 parses and decodes to what the probe logged. The idle prompt connection and empty port checks end without error. Two recorded DH sessions replayed through the session loop deliver exactly the logged keys and pointer events to the input layer. |
| `tunnel_tests` | With the system `ssh` client: a login and a frame go through the listener; the exchange is `mlkem768x25519-sha256` with default client settings; classical exchanges, unknown keys, shell, commands, SFTP, other forward targets and remote forwards are refused. |
| `ssh`, `passwd`, `config`, `launcher`, `backend` unit tests | Forward policy, key file parsing, password hashing and limits, settings, launcher generation (including shell-injection attempts), monitor choice, desktop names, the GNOME monitor layout and clipboard type list, the KDE desktop file, and that the `latam` keymap compiles. |
| `input::desktop` | Key mapping for GNOME and KDE: Mac modifiers, key codes, dead keys, keysym fallback, auto-repeat and release pairing. |
| `rfb` listener and `bonjour` unit tests | The server answers on every `rfb_listen` address; a wildcard on the loopback port covers loopback; an address not on the machine is an error; wrong passwords from parallel connections are answered a second apart; which interfaces and port a Bonjour record goes to. |
| wayshare's own tests | Carried over with the copied code. |

Limits of the replay tests: the logs do not contain the Diffie-Hellman key material, so the
exchange itself runs with a test client and message 16 blocks are re-encrypted from the
logged plaintext. The two clipboard data messages are redacted in the fixture and skipped.

## Run on a live Hyprland desktop (2026-12-12, Hyprland 0.57.2)

Driven by a script client on the same machine, through the SSH listener:

- Login, then a full 2560x1440 frame of the real desktop, visually correct.
- Pointer moves landed at the expected screen positions on the shared monitor.
- A six-second session using the Mac's recorded opening sequence (zlib encoding, automatic
  updates) stayed up and streamed.
- The generated launcher opened and closed its tunnel with the pinned host key (macOS's
  `open` and `pgrep -q` were stubbed).

Not run on the live desktop: key presses, clicks, scrolling, and pasting into the clipboard.

## GNOME and KDE in virtual machines (2026-12-13)

Ubuntu 26.04 cloud image in QEMU, one VM with `ubuntu-desktop-minimal` (GNOME Shell 50.1),
one with `plasma-desktop` (Plasma 6.6.7), both on Wayland with automatic login. The server
ran inside each VM; the client was `live_server` and `live_clipboard` in
`src/replay_tests.rs` (ignored by default), which log in like the Mac, replay its recorded
opening messages and then click, type and use the clipboard. Results were read from a
terminal running `cat > file`, from `wl-paste`, from QEMU screenshots and from the server
log.

| Check | GNOME 50.1 | Plasma 6.6.7 |
|---|---|---|
| Desktop detected over SSH, without `XDG_CURRENT_DESKTOP` | yes | yes |
| Frames (1280x800 BGRx over PipeWire) | yes | yes |
| Click focuses the window under it | yes | yes |
| Recorded Mac key events, desktop layout `latam` | `ñ ? ! @ á` right; `ü` typed as `ú` | same as GNOME |
| Keysym typing of a character missing from the layout (`ñ` on `us`) | dropped by Mutter | typed |
| Mac to Linux clipboard, data sent at once | pasted in a terminal | pasted in a terminal |
| Mac to Linux clipboard, promised then sent on paste | pasted in Text Editor | not run (same code as Hyprland) |
| Linux to Mac clipboard | copied in Text Editor, sent | `wl-copy`, sent |
| Screen locks during a session | connection ends with the reason | picture goes black; typing the password unlocks |
| Connecting while locked or idle-blanked | refused with the reason | (not run) |
| KDE desktop file written and accepted by KWin | | yes |

The `ü` case: the recording has the Mac send its dead-key placeholder and then `u` with
the plain dead-acute key code, so replaying by key position gives `ú`. Hyprland types by
key position too.

## Direct connections and Bonjour on this machine (2026-12-13)

A test-pattern server with `rfb_listen` on 192.168.50.11:5991, then on `[::]:5991`:
`live_server` logged in and received frames over the LAN address and over loopback; three
wrong passwords sent at once were answered about 1.4 s apart; `avahi-browse` showed the
`_rfb._tcp` record on the right port (only on `enp4s0` for the specific address), a name
already published on this machine moved to "#2", and the record was gone after the server
stopped.

## Verified with a real Mac (2026-12-12, Screen Sharing 6.1, macOS 26.7.2)

Seen in the server log and confirmed by the person at the Mac:

- macOS's ssh logs in to the 5922 listener with a key and negotiates
  `mlkem768x25519-sha256` with no client option.
- Type 30 login; the idle prompt connection closes quietly.
- The picture, at 2560x1440 with zlib, up to about 21 updates a second.
- The pointer, once the server sent a cursor image (before that no cursor was visible).
- Clipboard from the Mac to Linux (text, HTML, RTF).
- Clipboard from Linux to the Mac, once a request flagged 1 was answered with types only.

- Typing, right-click and scrolling: reported as working as expected, with the Latin
  American layout on both sides. This was a general report, not a key-by-key check.

## Direct connection from a real Mac (2026-12-14, v0.3.0, Screen Sharing 6.1, macOS 26.7.2)

`rfb_listen = ["[::]:5900"]` on this Hyprland machine, with ufw allowing 5900/tcp and
5353/udp from the LAN only. The person at the Mac connected without SSH, wrote to this
project's chat through the session, and confirmed each of:

- `vnc://192.168.50.11` in Screen Sharing;
- `vnc://cachyos-x8664.local`;
- Finder > Network > cachyos-x8664 > Share Screen... (the Bonjour record).

The server log showed the Mac's LAN address on port 5900 and the usual short connections
around the password prompt.

## Not yet verified with a real Mac

1. A key-by-key pass: á and ü through the dead key, Caps Lock, ⌘ and ⌥ shortcuts.
2. Images through the clipboard.
3. Whether Screen Sharing copes with the server ending its idle prompt connection after
   15 minutes.
4. The generated launcher on macOS itself (the session above used a hand-typed `ssh -L`).
5. Any session on GNOME or KDE from a real Mac.

Still out of scope: SRP login (type 36), dynamic resolution, stream encryption, the media
path.

## Manual check from a Mac

1. On Linux: `ennyn-vnc passwd`, add the Mac's public key to
   `~/.config/ennyn-vnc/authorized_keys`, open 5922/tcp, run `ENNYN_LOG=debug ennyn-vnc serve`.
2. On Linux: `ennyn-vnc launcher --host <address>`; copy `ennyn-connect.command` to the Mac.
3. On the Mac: double-click it and log in.
4. Work through the list above. The server log shows each connection, login and input
   summary; a refused forward or key is logged at info or warn level.

If the listener is the problem, the RFB server can be tested alone through openssh-server:
`ssh -N -L 5901:localhost:5900 you@linux-host`, then `open vnc://localhost:5901`.
