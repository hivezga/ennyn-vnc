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
| 8 | Packaging: user unit, install notes | Unit file in `contrib/`, not installed by any command | |
| 9 | CI and releases | Done | CI (fmt, clippy, tests in an Ubuntu 26.04 container) is green on GitHub; tag `v0.1.0` published x86_64 and aarch64 archives, and the x86_64 one was downloaded, checksum-verified and run |
| 10 | GNOME and KDE Plasma backends | Done; Mac check pending | unit tests; `live_server` and `live_clipboard` in Ubuntu 26.04 VMs (GNOME 50.1, Plasma 6.6.7) |
| 11 | Direct connections on a LAN or VPN (`rfb_listen`), listed in Finder with Bonjour | Done; Mac check pending | unit tests; `live_server` against a LAN address; record seen with `avahi-browse` |

## Next

1. Run the remaining Mac checks in TESTING.md, the launcher first.
2. Send the real cursor shape (text beam, hand) instead of always the arrow.
3. `ennyn-vnc setup`: one command for password, key, firewall hint, unit and launcher.
4. Remove the dormant media and display-configuration code from `rfb/session.rs`.
5. Decide on SRP (type 36) once it can be tested against the real client.
6. Other compositors: Sway and niri speak the same wlroots-style protocols as the Hyprland
   backend and need only a way to list monitors.
7. Run a GNOME and a KDE session from a real Mac.
8. From a Mac: open the Finder entry and connect directly over the LAN.

## Decisions taken

- New repository with files copied from wayshare, not a fork.
- Login type 30 only; SRP stays off until verified.
- A dedicated password stored as an Argon2id hash, not the Linux account password.
- The SSH tunnel stays the default and is never advertised. Direct connections are
  opt-in (`rfb_listen`) for LANs and VPNs; only those are advertised with Bonjour.
- A separate `authorized_keys` under `~/.config/ennyn-vnc`.
- Apache-2.0.
- GNOME and KDE through their own remote-desktop interfaces (Mutter's D-Bus services, KWin's
  screencast and fake-input), not the xdg-desktop-portal: no permission dialog, at the cost
  of private interfaces.
