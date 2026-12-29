# Architecture

Ennyn-vnc lets the Mac's built-in Screen Sharing app control a Wayland desktop with nothing
installed on the Mac. The server is one binary, `ennyn-vnc`, that runs inside the user's
desktop session and opens two listeners. A second one, `ennyn-vnc-tray`, holds the tray icon
and the settings window, so the server does not need GTK; it talks to the server through the
control socket. For how to use them, see [Settings and commands](SETTINGS.md).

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
                       (Hyprland, GNOME, KDE)       (Hyprland, GNOME, KDE)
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

Apple's RFB 3.889 dialect, from wayshare. It binds to loopback; the SSH listener
connects to it over loopback TCP. `rfb_listen` adds more addresses for direct connections
on a LAN or VPN; all listeners feed one accept loop, so the pre-login limits and the
one-at-a-time password check (a wrong password holds the turn for a second) apply across
them. Loopback TCP rather than an in-process pipe is deliberate:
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
| Not in the findings: Screen Sharing hides the Mac's cursor over the picture, and the capture leaves the desktop's cursor out. | The server sends a cursor image. |
| ClientInit flags `0xc1`; encodings 1011, 1002, 1107, 1109; message 10. | Tolerated and ignored, as in wayshare. Covered by replay tests. |
| Not in the findings: Screen Sharing turns a trackpad into wheel clicks unless the server accepts message 23. | Message 23 is advertised. Scrolling arrives in points with finger phases and goes to the desktop as finger scrolling; wayshare's decoder already handled it. The Mac's momentum events are dropped, because Linux toolkits add their own. KDE's fake-input cannot pass on that the fingers lifted, so scrolling there may stop dead instead of coasting (not tested). |
| A Bonjour `_rfb._tcp` record makes Finder connect straight to the advertised port. | Only a direct `rfb_listen` port is advertised (`src/bonjour.rs`, through Avahi's D-Bus API, on the interfaces holding those addresses); the loopback port behind the SSH tunnel never is. |

## Backends

`src/backend/mod.rs` picks the desktop (the `desktop` setting, else `XDG_CURRENT_DESKTOP`,
else whichever compositor answers: a Hyprland socket, Mutter's or KWin's D-Bus name) and
the monitor (the configured one, else the only one, else the focused one; GNOME has no
focus per monitor, so its primary monitor stands in). Each desktop is reached the way its
own remote-desktop tool reaches it, so no portal dialog is involved.

The capture leaves the desktop's cursor out and Screen Sharing hides the Mac's own cursor
over the picture, so the server sends a cursor image and the viewer draws it at its own
mouse position. Each backend keeps a `CursorCell` with the desktop's latest cursor; every
session's `LiveCursor` picks it up each tick and sends it when it changes, starting from the
cursor theme's arrow (`src/cursor.rs`).

- GNOME and KDE send the cursor as PipeWire buffer metadata (`SPA_META_Cursor`) beside the
  picture. The metadata size is asked for as a range: Mutter offers room for 384x384 and
  KWin for 256x256, and a fixed request that matches neither gets no metadata at all.
- Hyprland is asked through an ext-image-copy-capture-v1 pointer cursor session
  (`backend/ext_cursor.rs`). Hyprland 0.57 fills it only for cursors a program supplies as
  a surface; the cursors it draws itself by name (cursor-shape-v1, what most programs use)
  come back fully transparent and are dropped, so the arrow stays.

### Hyprland (`backend/hyprland.rs`)

All three use Wayland protocols directly.

- Monitors: Hyprland's request socket.
- Capture: `ext-image-copy-capture-v1`, falling back to `wlr-screencopy`, read back to CPU
  memory (through `wl_shm` when the GPU buffer cannot be mapped, as on the development
  machine).
- Input: `zwp_virtual_keyboard_v1` and `zwlr_virtual_pointer_v1`, with a keymap built from
  `[keyboard]` in the config and uploaded by the server.
- Clipboard: `ext_data_control_v1`.

### GNOME (`backend/gnome.rs`)

Mutter's private D-Bus services, the ones gnome-remote-desktop uses. Mutter checks no
caller, so they need no setup.

- Monitors: `org.gnome.Mutter.DisplayConfig.GetCurrentState`.
- Capture: per logged-in viewer, an `org.gnome.Mutter.RemoteDesktop` session with a linked
  `org.gnome.Mutter.ScreenCast` stream of the monitor (cursor as metadata). Frames arrive over
  PipeWire (`backend/pipewire.rs`) in shared memory, BGRx.
- Input: `Notify*` calls on that session. Stream coordinates equal framebuffer pixels.
- Clipboard: the session's `EnableClipboard`, `SetSelection`, `SelectionRead`,
  `SelectionWrite`. It follows the newest session; Mutter has no clipboard access outside
  one. GNOME 50 sends the MIME list in `SelectionOwnerChanged` as `(as)`, not `as`.
- All D-Bus work runs on one thread with its own Tokio runtime (zbus); callers send it
  commands.
- GNOME Shell inhibits remote access whenever the shield is up (locked or idle-blanked):
  Mutter closes every session and refuses new ones. The server ends the viewer's connection
  with that reason rather than showing a frozen picture.

### KDE Plasma (`backend/kde.rs`)

KWin's own Wayland protocols, the ones krfb uses.

- Monitors: `wl_output` and `xdg-output`; KWin's `activeOutputName` (D-Bus) stands in for
  the focused monitor.
- Capture: `zkde_screencast_unstable_v1` `stream_output` (cursor as metadata), then
  PipeWire as on GNOME.
- Input: `org_kde_kwin_fake_input`. Pointer positions are mapped into KWin's logical
  coordinates through the monitor's position and scale.
- Clipboard: `ext_data_control_v1`, the same code as on Hyprland.
- KWin offers the screencast and fake-input protocols only to programs whose desktop file
  lists them in `X-KDE-Wayland-Interfaces`, matched by executable path (Plasma 6.6; KWin's
  development branch drops the check for unsandboxed programs). `serve` writes
  `~/.local/share/applications/ennyn-vnc.desktop` and rebuilds the KService cache. The
  protocol XML files in `protocols/` come from plasma-wayland-protocols (LGPL-2.1-or-later)
  and are only used to generate the client bindings.

### Keyboard on GNOME and KDE (`input/desktop.rs`)

Neither desktop lets a client upload a keymap, so the server does not build one. Mac
modifiers and keys sent with a Mac key code become evdev codes, read through the desktop's
own layout; any other character is sent as a keysym and the compositor finds the key and
Shift or AltGr level. Screen Sharing sends key codes for typed text, so the desktop's
layout must match the Mac's, as `[keyboard]` must on Hyprland.

## New code

| File | Purpose |
|---|---|
| `src/main.rs` | the `ennyn-vnc` command and `serve` |
| `src/ssh.rs` | the SSH listener and its forward policy |
| `src/passwd.rs` | the Argon2id password file |
| `src/config.rs` | `config.toml` and file locations |
| `src/backend/` | desktop detection, monitor choice, and the Hyprland, GNOME and KDE backends |
| `src/backend/pipewire.rs` | frames from a PipeWire screen-cast stream |
| `src/input/desktop.rs` | key and pointer mapping for desktops that inject input themselves |
| `src/launcher.rs` | the Mac `.command` script |
| `src/backend/ext_cursor.rs` | the cursor through an ext-image-copy-capture cursor session |
| `src/backend/wlroots.rs` | Sway and niri: monitors through `swaymsg` and `niri msg` |
| `src/backend/virtual_output.rs` | headless outputs for `virtual_display` on Hyprland and Sway |
| `src/control.rs` | the control socket: status, monitor switch, disconnect, approvals |
| `src/viewers.rs` | connected viewers, for status and disconnecting |
| `src/approval.rs` | `approve = true`: the notification and the waiting logins |
| `src/config_edit.rs` | changing `config.toml` while keeping its comments |
| `src/setup.rs` | `ennyn-vnc setup` |
| `src/service.rs` | starting and restarting the user service when settings are saved |
| `src/unattended.rs` | `lock_on_start` and automatic-login hints |
| `src/bin/ennyn-vnc-tray/` | the tray icon and the GTK settings window |
| `src/firewall.rs` | showing, opening and closing the ports in ufw or firewalld |
| `src/bonjour.rs` | the Bonjour record for a direct `rfb_listen` address, through Avahi |

## Tests

`src/replay_tests.rs` replays the recorded client bytes in
`tests/fixtures/macos-findings/logs` through the parser, the handshake and a full session.
`src/tunnel_tests.rs` drives the SSH listener with the system `ssh` client. See
[TESTING.md](TESTING.md) for what is and is not verified.
`tests/fixtures/macos-findings/FINDINGS.md` is the source of truth for client behaviour.
