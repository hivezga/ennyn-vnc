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

## Next

1. Run the remaining Mac checks in TESTING.md, the launcher first.
2. Send the real cursor shape (text beam, hand) instead of always the arrow.
3. `ennyn-vnc setup`: one command for password, key, firewall hint, unit and launcher.
4. Remove the dormant media and display-configuration code from `rfb/session.rs`.
5. Decide on SRP (type 36) once it can be tested against the real client.
6. Other compositors: the capture and input protocols are wlroots-style; Sway and niri
   are plausible, GNOME and KDE would need a portal backend.

## Decisions taken

- New repository with files copied from wayshare, not a fork.
- Login type 30 only; SRP stays off until verified.
- A dedicated password stored as an Argon2id hash, not the Linux account password.
- No Bonjour advertisement.
- A separate `authorized_keys` under `~/.config/ennyn-vnc`.
- Apache-2.0.
