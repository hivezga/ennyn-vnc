# Plan

Each milestone lists how it is checked. "Mac check" items are tracked in
[TESTING.md](TESTING.md) until someone has run them with Screen Sharing.

| # | Milestone | State | Checked by |
|---|---|---|---|
| 1 | Protocol core from wayshare, with the handshake changes from the Mac findings | Done | `replay_tests` |
| 2 | `serve` and `passwd`: loopback RFB server, type 30 login against an Argon2id hash | Done | unit tests; live login |
| 3 | SSH listener: keys only, forward to the RFB port only, ML-KEM only | Done | `tunnel_tests` with OpenSSH 10.6; Mac check pending |
| 4 | Screen capture on Hyprland | Done | live frame; Mac check pending |
| 5 | Keyboard and pointer injection | Built | pointer live; keys by replay only; Mac check pending |
| 6 | Clipboard | Built | backend starts and reads the selection; Mac check pending |
| 7 | Mac launcher | Done | generation tests; tunnel part run with stubs; Mac check pending |
| 8 | Packaging: user unit, install notes | Unit file in `contrib/`, not installed by any command | |

## Next

1. Run the Mac checks in TESTING.md and fix what they find. Scroll direction and the
   keyboard are the likeliest to need changes.
2. Hide the compositor cursor during a session and send the cursor image separately, as
   wayshare does, to remove the doubled cursor.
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
