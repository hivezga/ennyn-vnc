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
| `ssh`, `passwd`, `config`, `launcher`, `backend` unit tests | Forward policy, key file parsing, password hashing and limits, settings, launcher generation (including shell-injection attempts), monitor choice, and that the `latam` keymap compiles. |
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

## Verified with a real Mac (2026-12-12, Screen Sharing 6.1, macOS 26.7.2)

Seen in the server log and confirmed by the person at the Mac:

- macOS's ssh logs in to the 5922 listener with a key and negotiates
  `mlkem768x25519-sha256` with no client option.
- Type 30 login; the idle prompt connection closes quietly.
- The picture, at 2560x1440 with zlib, up to about 21 updates a second.
- The pointer, once the server sent a cursor image (before that no cursor was visible).
- Clipboard from the Mac to Linux (text, HTML, RTF).
- Clipboard from Linux to the Mac, once a request flagged 1 was answered with types only.

Seen in the log but not confirmed as correct on screen: key presses (168 events with Mac
key codes), left and right button events, wheel events.

## Not yet verified with a real Mac

1. That typed characters come out right: ñ, á and ü through the dead key, ¿ ¡ @, Caps
   Lock, ⌘ and ⌥ shortcuts.
2. Scroll direction, and that right-click opens a context menu.
3. Images through the clipboard.
4. Whether Screen Sharing copes with the server ending its idle prompt connection after
   15 minutes.
5. The generated launcher on macOS itself (the session above used a hand-typed `ssh -L`).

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
