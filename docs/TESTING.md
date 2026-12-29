# Testing

## Automated

```sh
cargo test
cargo clippy --all-targets
```

| Tests | What they prove |
|---|---|
| `replay_tests` | Every client message recorded from Screen Sharing 6.1 parses and decodes to what the probe logged. The idle prompt connection and empty port checks end without error. Two recorded DH sessions replayed through the session loop deliver exactly the logged keys and pointer events to the input layer. |
| `replay_tests` (trackpad) | Six message 23 packets captured from Screen Sharing's trackpad scrolling become finger scrolling in the right direction, a stop when the fingers lift, and nothing for momentum or the duplicate gesture events. |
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

## GNOME from a real Mac (2026-12-14, v0.3.0, Screen Sharing 6.1, macOS 26.7.2)

The Ubuntu 26.04 GNOME 50.1 VM, with `rfb_listen = ["[::]:5900"]` and the host forwarding
LAN port 5901 to it, listed in Finder through a record published on the host. Connected
directly (no SSH); Mutter's screen cast started on Virtual-1. The person at the Mac reported
the picture, typing and the clipboard working. A wrong name was refused and the next login
succeeded.

## KDE from a real Mac (2026-12-14, v0.3.0, Screen Sharing 6.1, macOS 26.7.3)

The Ubuntu 26.04 Plasma 6.6.7 VM, set up as for GNOME above (direct connection through LAN
port 5901, Finder record from the host). At first Screen Sharing logged in and hung up at
once, about a thousand times in a row: KDE's clipboard held empty text, the server sent it
as an empty ServerCutText, and the client drops the connection on that. With text in the
clipboard the session stayed up, and the person at the Mac reported typing and the
clipboard working both ways. The server now never sends an empty ServerCutText
(`empty_clipboard_is_not_sent`); that build has not yet been run against the Mac.

## Cursor shapes (2026-12-14, before release)

Server debug logs while `live_server` logged in and clicked:

- GNOME 50.1 VM: Mutter sent cursor metadata (384x384 region); clicking into Text Editor
  changed the cursor to a 24x24 image with hotspot (11, 12), which went to the viewer.
- Plasma 6.6.7 VM: KWin sent cursor metadata (256x256 region); the Breeze arrow (32x32,
  hotspot (4, 4)) switched to the text beam (hotspot (16, 15)) over Konsole and back, and a
  new session started with the current shape.
- Hyprland 0.57.2 (this machine, capture only): the cursor session reported size and
  hotspot changes, but every image was fully transparent, so the viewer kept the theme
  arrow; sessions ran as before.
- Not yet seen from a real Mac.

## Sway, monitor switching, approvals, tray and setup (2026-12-14, before release)

- Sway 1.11, headless in the Ubuntu VM (no GPU, pixman): detected from `XDG_CURRENT_DESKTOP`
  and listed through `swaymsg`; capture fell back to wl_shm as there is no render node;
  `live_server` clicked into foot and typed "hello sway", which arrived. Its clipboard could
  not be tried: headless Sway has no seat without input devices. niri: parser tests only
  (no Ubuntu package).
- Monitor switching on this Hyprland machine (capture only): `ennyn-vnc output DP-3` moved a
  connected test viewer from DP-1 (3440x1440) to DP-3 (2560x1440); a wrong name was refused.
- Approvals in the GNOME VM: the notification showed Allow, View only and Deny; clicking
  Allow and answering `ennyn-vnc approve 1 --view-only` both let the viewer in as asked.
- Tray and settings window in the GNOME VM (AppIndicator extension): icon, menu, settings
  window, and Save rewriting `config.toml` with a restart offer.
- Setting up from the settings window alone on Ubuntu 26.04 (GNOME VM, `.deb` installed,
  no config, service disabled, ufw on): password set, Open asked for the password through
  GNOME's prompt and showed 5353/udp, 5900/tcp and 5922/tcp open although Ubuntu keeps
  ufw's rule files readable by root only, Save enabled and started the server, and a
  client from 10.0.2.2 got the RFB greeting with security type 30 on port 5900. A later
  Save restarted the server by itself. With ufw off, the window says nothing needs opening.
- `ennyn-vnc setup --yes --direct --key` in the GNOME VM: key added, user service written,
  enabled and started, tray installed and started, firewall commands printed. The `.deb`
  installed with apt on Ubuntu 26.04.
- Clipboard images: PNG both ways in a session test; not tried with a Mac.
- Virtual displays (`virtual_display = "1600x900"`): GNOME VM (Mutter added a 1600x900
  monitor for the viewer and removed it after), KDE VM (KWin's "Virtual-Ennyn-vnc", input
  mapped onto it), headless Sway (HEADLESS-2 created, captured, typed into, unplugged).
  Hyprland 0.57.2 on this machine (capture only): `ennyn-vnc-PID-1` was created at
  1600x900, captured and removed when the viewer left, and a planted leftover
  (`ennyn-vnc-999999-1`) was removed at startup. Sizing it needed `hyprctl eval` with the
  Lua config API: 0.57 with a Lua config answers `keyword` with "unknown request".
- After the review fixes (GNOME VM): wlr-screencopy through wl_shm on headless Sway
  (`ENNYN_CAPTURE=wlr`, no render node) captured and typed; two viewers connecting at once
  each got their own 1600x900 virtual display, made one after the other; `setup` run twice
  restarted the service only the first time (its unit had changed).
- `lock_on_start` in the KDE VM (automatic login): locked when the server started,
  unlocked by typing the password through a viewer, not locked again on a server restart.

## Hyprland from a real Mac (2026-12-14, before release, Screen Sharing 6.1, macOS 26.7.3)

A debug build on this machine, reached directly on port 5901 with `approve = true`:

- Approval: the notification's Allow let the viewer in with control; View only let it
  watch with mouse and keyboard ignored.
- Screen, mouse and keyboard worked; the tray's Shared monitor switched the picture to
  DP-3 live; the tray's Disconnect dropped the Mac.
- Session encryption first stalled: Screen Sharing sent message 18 (cmd 1, method 1), took
  the 1103 key update and switched its own stream (cmd 2), then sat at "Connecting".
  Advertising message 18 makes it treat the server as a Mac (wayshare issue 39): it waits
  for DisplayInfo2 after SetEncodings, encrypts key and mouse events with the new stream key,
  and sends message 8 (a pad byte and a big-endian f64 scale, 1.0 seen) on every scaling or
  full-screen change, after which it has dropped the cursor it was given. With display info
  sent, the event key switched, and the cursor, display info and a full frame sent again on
  message 8, the session ran encrypted both ways: picture, mouse, keyboard, scaling on and
  off, full screen and quality switches, cursor kept throughout.

## Saving settings and closing the firewall (2026-12-22, for 0.4.4)

In an Ubuntu 24.04 container, with scripts standing in for `systemctl`, `journalctl`, `ufw`
and `pkexec`, and a real server showing the test pattern:

- Save started the service, restarted it after a change, and left it alone when nothing had
  changed, when a viewer was connected or waiting for approval, when the server was started by
  hand, and with another `--config-dir`. An edited unit and a removed autostart entry stayed as
  they were. When the server could not start, the window showed its own error.
- With direct connections switched off, Close removed the 5900 rule as well. The firewall row
  kept waiting while a switch was changed during the password prompt.

Not yet repeated on a real desktop with systemd, ufw and polkit.

## Trackpad scrolling from a real Mac (2026-12-28, before release, Screen Sharing 6.1)

A release build of the change on Hyprland, connected to directly, with a type 30 login:

- The person at the Mac scrolled with the trackpad and reported it smooth. The server log
  counted at least 556 message 23 scroll events, with no parse errors.
- The GestureScroll events that repeat the same movement were dropped as intended. So were
  pinches (Magnify), which ennyn does not support.

Not checked: whether scrolling coasts after a flick, a notched mouse wheel, and GNOME and KDE.

## Not yet verified with a real Mac

1. A key-by-key pass: á and ü through the dead key, Caps Lock, ⌘ and ⌥ shortcuts.
2. Images through the clipboard.
3. Whether Screen Sharing copes with the server ending its idle prompt connection after
   15 minutes.
4. The generated launcher on macOS itself (the session above used a hand-typed `ssh -L`).
5. Cursor shapes on GNOME and KDE (seen in debug logs in the VMs only).
6. Session encryption on GNOME and KDE, and message 8 with a scale other than 1.0.

Still out of scope: SRP login (type 36), dynamic resolution, the media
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
