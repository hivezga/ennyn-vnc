# Plan

Each milestone lists how it is checked. "Mac check" items are tracked in
[TESTING.md](TESTING.md) until someone has run them with Screen Sharing.

| # | Milestone | State | Checked by |
|---|---|---|---|
| 1 | Protocol core from wayshare, with the handshake changes from the Mac findings | Done | `replay_tests` |
| 2 | `serve` and `passwd`: loopback RFB server, type 30 login against an Argon2id hash | Done | unit tests; live login |
| 3 | SSH listener: keys only, forward to the RFB port only, ML-KEM only | Done | `tunnel_tests` with OpenSSH 10.6; Mac session |
| 4 | Screen capture on Hyprland | Done | live frame; Mac session |
| 5 | Keyboard and pointer injection | Done | replay tests; Mac session (general report, no key-by-key pass) |
| 6 | Clipboard | Done for text | both directions pasted in a Mac session; images untested |
| 7 | Mac launcher | Done | generation tests; tunnel part run with stubs; Mac check pending |
| 8 | Packaging: user unit, install notes | Done; `setup` and the settings window install the unit | see 16 |
| 9 | CI and releases | Done | CI (fmt, clippy, tests in an Ubuntu 26.04 container) is green on GitHub; tag `v0.1.0` published x86_64 and aarch64 archives, and the x86_64 one was downloaded, checksum-verified and run |
| 10 | GNOME and KDE Plasma backends | Done | unit tests; `live_server` and `live_clipboard` in Ubuntu 26.04 VMs (GNOME 50.1, Plasma 6.6.7); GNOME and KDE sessions from a Mac |
| 11 | Direct connections on a LAN or VPN (`rfb_listen`), listed in Finder with Bonjour | Done | unit tests; `live_server` against a LAN address; record seen with `avahi-browse`; Mac session by IP, by `.local` name and from Finder |
| 12 | Real cursor shapes | Done on GNOME and KDE; Hyprland keeps the arrow | VM debug logs; Mac check pending |
| 13 | Monitor switching, control socket, `status`/`output`/`disconnect` | Done | unit tests; live switch on this Hyprland machine |
| 14 | Approval prompt and view-only (off by default) | Done | unit tests; notification buttons in the GNOME VM |
| 15 | Tray icon and settings window (`ennyn-vnc-tray`), enough to set a machine up | Done | GNOME VM; Save after 0.4.3 with stand-ins, see TESTING.md |
| 16 | `ennyn-vnc setup`, `.deb`, PKGBUILD | Done | GNOME VM; `.deb` installed on Ubuntu 26.04 |
| 17 | Sway and niri | Sway done; niri untested | headless Sway in a VM; niri parser tests |
| 18 | Virtual displays (`virtual_display`) | Done | GNOME, KDE and Sway VMs; Hyprland on this machine |
| 19 | Reachable after a reboot: automatic login plus `lock_on_start` | Done; not on GNOME | KDE VM: locked at start, unlocked by typing |
| 20 | Session encryption (`encrypt`) | Done; off by default | end-to-end test; Screen Sharing 6.1 on Hyprland |
| 21 | Firewall open and close (`ennyn-vnc firewall`, settings window) | Done | parser tests; ufw on the development machine, both buttons; Close after 0.4.3 with stand-ins |

## Next

1. Decide whether `encrypt` defaults to on, after a Mac check on GNOME and KDE.
2. The remaining Mac checks in TESTING.md: cursor shapes, clipboard images and the launcher.
3. File transfer: reverse-engineer Screen Sharing's file copy with probes on a Mac.
4. The real cursor shape on Hyprland, once Hyprland's cursor capture covers the cursors it
   draws itself.
5. Try niri on a real session.
6. Remove the dormant media and display-configuration code from `rfb/session.rs`.
7. Decide on SRP (type 36) once it can be tested against the real client.

## Decisions taken

- New repository with files copied from wayshare, not a fork.
- Login type 30 only; SRP stays off until verified.
- A dedicated password stored as an Argon2id hash, not the Linux account password.
- No true login-screen server: it would need root and each display manager's greeter.
  Automatic login plus `lock_on_start` covers reboots on KDE, Hyprland and Sway.
- No sound: Screen Sharing plays it only in High Performance mode, Mac to Mac.
- The tray is a separate binary behind the `tray` feature, so the server never links GTK.
- The SSH tunnel stays the default and is never advertised. Direct connections are
  opt-in (`rfb_listen`) for LANs and VPNs; only those are advertised with Bonjour.
- A separate `authorized_keys` under `~/.config/ennyn-vnc`.
- Apache-2.0.
- GNOME and KDE through their own remote-desktop interfaces (Mutter's D-Bus services, KWin's
  screencast and fake-input), not the xdg-desktop-portal: no permission dialog, at the cost
  of private interfaces.
