//! The settings window: the same settings as `config.toml`, the Screen Sharing password,
//! and how a Mac connects. Saving rewrites `config.toml` (comments kept) and makes the
//! server use it: it starts the server (and has it start with the session) when it is not
//! running, and restarts it when no viewer is connected; the monitor applies at once.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use adw::prelude::*;
use ennyn_vnc::config::Settings;
use ennyn_vnc::config_edit::ConfigFile;
use ennyn_vnc::control::{self, Request, Status};
use ennyn_vnc::firewall;
use ennyn_vnc::passwd::PasswordFile;

/// The direct-connection address the switch turns on.
const DIRECT: &str = "[::]:5900";

pub fn open(app: &adw::Application, dir: &Path) {
    if let Some(w) = app
        .windows()
        .into_iter()
        .find(|w| w.widget_name() == "settings")
    {
        w.present();
        return;
    }
    // Asking the server and listing monitors can take a moment (or time out); do it off the
    // UI thread and build the window when the answer is in.
    let (tx, rx) = async_channel::bounded(1);
    let worker_dir = dir.to_path_buf();
    std::thread::spawn(move || {
        let status = crate::tray::fetch(&worker_dir);
        let _ = tx.send_blocking((
            monitor_names(&worker_dir, status.as_ref()),
            status.is_some(),
        ));
    });
    let app = app.clone();
    let dir = dir.to_path_buf();
    gtk::glib::spawn_future_local(async move {
        let Ok((monitors, running)) = rx.recv().await else {
            return;
        };
        match build(&app, &dir, monitors, running) {
            Ok(w) => w.present(),
            Err(e) => {
                let d = adw::AlertDialog::new(Some("Ennyn-vnc settings"), Some(&format!("{e:#}")));
                d.add_response("ok", "Close");
                let w = adw::ApplicationWindow::builder().application(&app).build();
                d.present(Some(&w));
            }
        }
    });
}

/// The monitors to offer: from the running server, else from the desktop directly.
fn monitor_names(dir: &Path, status: Option<&Status>) -> Vec<String> {
    if let Some(s) = status {
        return s.monitors.iter().map(|m| m.name.clone()).collect();
    }
    let desktop = Settings::load(dir).ok().and_then(|s| s.desktop);
    ennyn_vnc::backend::detect(desktop)
        .and_then(ennyn_vnc::backend::monitors)
        .map(|l| {
            l.into_iter()
                .filter(|m| !m.disabled)
                .map(|m| m.name)
                .collect()
        })
        .unwrap_or_default()
}

/// Runs `work` on a thread and `then` with its result on the UI thread.
fn off_ui<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    then: impl FnOnce(T) + 'static,
) {
    let (tx, rx) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let _ = tx.send_blocking(work());
    });
    gtk::glib::spawn_future_local(async move {
        if let Ok(v) = rx.recv().await {
            then(v);
        }
    });
}

/// What the "Connect from a Mac" row says: what to do next, or how to connect.
fn connect_text(direct_on: bool, password_set: bool, running: bool) -> (String, String) {
    let host = format!("{}.local", ennyn_vnc::config::host_name());
    if !password_set {
        (
            "First set the password, at the bottom".into(),
            "Screen Sharing cannot log in without it".into(),
        )
    } else if !running {
        (
            "The server is not running".into(),
            "Save starts it, and from then on with each session".into(),
        )
    } else if direct_on {
        (
            "In Screen Sharing, or Finder > Network".into(),
            format!("vnc://{host}"),
        )
    } else {
        (
            "Turn on direct connections below for vnc:// alone".into(),
            "Through SSH, with the launcher script".into(),
        )
    }
}

/// The settings as saved, with the window's network switches applied, so the firewall
/// buttons open the ports the switches ask for before Save.
fn with_switches(dir: &Path, direct: bool, bonjour: bool) -> anyhow::Result<Settings> {
    let mut s = Settings::load(dir)?;
    if !direct {
        s.rfb_listen.clear();
    } else if s.rfb_listen.is_empty() {
        s.rfb_listen = vec![DIRECT.parse()?];
    }
    s.bonjour = bonjour;
    Ok(s)
}

/// The `ennyn-vnc` program next to this one, else the one on PATH.
fn server_program() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.canonicalize().ok())
        .map(|p| p.with_file_name("ennyn-vnc"))
        .filter(|p| p.exists())
        .unwrap_or_else(|| PathBuf::from("ennyn-vnc"))
}

/// Makes the server start with the session and starts it, then waits until it answers.
fn start_server(dir: &Path) -> anyhow::Result<()> {
    let exe = server_program();
    if exe.is_absolute() {
        ennyn_vnc::setup::install_service(&exe)?;
    } else {
        anyhow::bail!("ennyn-vnc is not installed next to ennyn-vnc-tray or on PATH");
    }
    // The tray comes back with the session too.
    if let Ok(tray) = std::env::current_exe().and_then(|p| p.canonicalize()) {
        let _ = ennyn_vnc::setup::install_tray(&tray);
    }
    systemctl(&["start", "ennyn-vnc"])?;
    wait_until_running(dir)
}

fn systemctl(args: &[&str]) -> anyhow::Result<()> {
    let st = std::process::Command::new("systemctl")
        .arg("--user")
        .args(args)
        .status()?;
    anyhow::ensure!(st.success(), "systemctl --user {} failed", args.join(" "));
    Ok(())
}

/// Waits up to ten seconds for the server to answer; on failure, says why from its log.
fn wait_until_running(dir: &Path) -> anyhow::Result<()> {
    for _ in 0..20 {
        std::thread::sleep(std::time::Duration::from_millis(500));
        if crate::tray::fetch(dir).is_some() {
            return Ok(());
        }
    }
    let log = std::process::Command::new("journalctl")
        .args([
            "--user",
            "-u",
            "ennyn-vnc",
            "-n",
            "1",
            "-o",
            "cat",
            "-p",
            "warning",
        ])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    if log.is_empty() {
        anyhow::bail!("the server did not start; see `journalctl --user -u ennyn-vnc`")
    }
    anyhow::bail!("the server did not start: {log}")
}

fn build(
    app: &adw::Application,
    dir: &Path,
    mut monitor_names: Vec<String>,
    running: bool,
) -> anyhow::Result<adw::ApplicationWindow> {
    // A fresh install has no config directory yet; the password and config go in it.
    ennyn_vnc::config::ensure_dir(dir)?;
    let settings = Settings::load(dir)?;
    let dir: PathBuf = dir.to_path_buf();

    let page = adw::PreferencesPage::new();
    let toast = adw::ToastOverlay::new();

    // How to connect.
    let connect = adw::PreferencesGroup::builder()
        .title("Connect from a Mac")
        .build();
    let direct_on = !settings.rfb_listen.is_empty();
    let password_set = PasswordFile::load(&dir.join("passwd")).is_ok();
    let (title, subtitle) = connect_text(direct_on, password_set, running);
    // "property" shows the subtitle as the value and the title as its label.
    let how = adw::ActionRow::builder()
        .title(title)
        .subtitle(subtitle)
        .build();
    how.add_css_class("property");
    connect.add(&how);
    page.add(&connect);

    // What is shared.
    let sharing = adw::PreferencesGroup::builder().title("Sharing").build();
    let name = adw::EntryRow::builder()
        .title("Name shown in Screen Sharing")
        .text(settings.name.clone().unwrap_or_default())
        .build();
    sharing.add(&name);
    if let Some(o) = &settings.output
        && !monitor_names.contains(o)
    {
        monitor_names.push(o.clone());
    }
    let mut labels = vec!["The focused one".to_string()];
    labels.extend(monitor_names.iter().cloned());
    let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    let monitor = adw::ComboRow::builder()
        .title("Monitor")
        .subtitle("Changes at once, also for connected viewers")
        .model(&gtk::StringList::new(&label_refs))
        .build();
    let selected = settings
        .output
        .as_ref()
        .and_then(|o| monitor_names.iter().position(|n| n == o))
        .map_or(0, |i| i + 1);
    monitor.set_selected(selected as u32);
    sharing.add(&monitor);
    let virtual_display = adw::EntryRow::builder()
        .title("Virtual display for viewers, such as 1920x1080 (empty: off)")
        .text(settings.virtual_display.clone().unwrap_or_default())
        .build();
    sharing.add(&virtual_display);
    page.add(&sharing);

    // What viewers may do.
    let access = adw::PreferencesGroup::builder().title("Viewers").build();
    let switch = |title: &str, subtitle: &str, on: bool| {
        let s = adw::SwitchRow::builder()
            .title(title)
            .subtitle(subtitle)
            .active(on)
            .build();
        access.add(&s);
        s
    };
    let input = switch(
        "Allow control",
        "Keyboard and pointer from the Mac",
        settings.input,
    );
    let clipboard = switch(
        "Share the clipboard",
        "Copy on one side, paste on the other",
        settings.clipboard,
    );
    let approve = switch(
        "Ask before each viewer connects",
        "A notification here: Allow, View only or Deny",
        settings.approve,
    );
    let view_only = switch(
        "View only",
        "Viewers can watch but not type, click or paste",
        settings.view_only,
    );
    page.add(&access);

    // Network.
    let net = adw::PreferencesGroup::builder()
        .title("Network")
        .description("Direct connections protect only the password unless encryption is on; use them on your own network or a VPN.")
        .build();
    let direct = adw::SwitchRow::builder()
        .title("Allow direct connections")
        .subtitle("vnc:// on port 5900, without SSH")
        .active(direct_on)
        .build();
    net.add(&direct);
    let bonjour = adw::SwitchRow::builder()
        .title("Show in Finder")
        .subtitle("Bonjour, for Macs on the same network")
        .active(settings.bonjour)
        .build();
    net.add(&bonjour);
    let encrypt = adw::SwitchRow::builder()
        .title("Encrypt the whole session")
        .subtitle("AES on top of the login; checked with Screen Sharing 6.1")
        .active(settings.encrypt)
        .build();
    net.add(&encrypt);
    page.add(&net);

    // Firewall.
    let fw_group = adw::PreferencesGroup::builder()
        .title("Firewall")
        .description(
            "Opening allows only the networks this computer is on. Both ask for your password.",
        )
        .build();
    let fw_row = adw::ActionRow::builder()
        .title("Ports for the Mac")
        .subtitle("Checking…")
        .build();
    let fw_open = gtk::Button::builder()
        .label("Open")
        .valign(gtk::Align::Center)
        .sensitive(false)
        .build();
    let fw_close = gtk::Button::builder()
        .label("Close")
        .valign(gtk::Align::Center)
        .sensitive(false)
        .build();
    fw_row.add_suffix(&fw_open);
    fw_row.add_suffix(&fw_close);
    fw_group.add(&fw_row);
    page.add(&fw_group);
    let fw_show = {
        let (row, open, close) = (fw_row.clone(), fw_open.clone(), fw_close.clone());
        move |st: anyhow::Result<firewall::Status>| match st {
            Ok(st) => {
                row.set_subtitle(&st.summary());
                let rules: Vec<String> = st.rules.iter().map(|r| r.to_string()).collect();
                row.set_tooltip_text((!rules.is_empty()).then(|| rules.join("\n")).as_deref());
                open.set_visible(st.manager.is_some());
                close.set_visible(st.manager.is_some());
                open.set_sensitive(st.manager.is_some() && !st.all_open());
                close.set_sensitive(!st.rules.is_empty() || !st.known);
            }
            Err(e) => {
                row.set_subtitle(&format!("{e:#}"));
                open.set_sensitive(false);
                close.set_sensitive(false);
            }
        }
    };
    let fw_refresh = {
        let (dir, show) = (dir.clone(), fw_show.clone());
        let (direct, bonjour) = (direct.clone(), bonjour.clone());
        move || {
            let (dir, show) = (dir.clone(), show.clone());
            let (d, b) = (direct.is_active(), bonjour.is_active());
            off_ui(
                move || with_switches(&dir, d, b).and_then(|s| firewall::status(&s)),
                show,
            );
        }
    };
    fw_refresh();
    for switch in [&direct, &bonjour] {
        let refresh = fw_refresh.clone();
        switch.connect_active_notify(move |_| refresh());
    }
    for (button, opening) in [(fw_open.clone(), true), (fw_close.clone(), false)] {
        let (dir, toast, show, row) = (dir.clone(), toast.clone(), fw_show.clone(), fw_row.clone());
        let (open, close) = (fw_open.clone(), fw_close.clone());
        let (direct, bonjour) = (direct.clone(), bonjour.clone());
        button.connect_clicked(move |_| {
            open.set_sensitive(false);
            close.set_sensitive(false);
            row.set_subtitle("Waiting for your password…");
            let (dir, toast, show) = (dir.clone(), toast.clone(), show.clone());
            let dir2 = dir.clone();
            let (d, b) = (direct.is_active(), bonjour.is_active());
            off_ui(
                move || {
                    let s = with_switches(&dir, d, b)?;
                    if opening {
                        firewall::open(&s)
                    } else {
                        firewall::close(&s)
                    }
                },
                move |r: anyhow::Result<firewall::Status>| {
                    if let Err(e) = &r {
                        toast.add_toast(adw::Toast::new(&format!("{e:#}")));
                        // Show the real state again, whatever failed.
                        off_ui(
                            move || with_switches(&dir2, d, b).and_then(|s| firewall::status(&s)),
                            show,
                        );
                    } else {
                        show(r);
                    }
                },
            );
        });
    }

    // Password.
    let login = adw::PreferencesGroup::builder()
        .title("Screen Sharing login")
        .description("The name and password Screen Sharing asks for")
        .build();
    let current_user = PasswordFile::load(&dir.join("passwd"))
        .map(|p| p.username().to_string())
        .ok();
    let user = adw::EntryRow::builder()
        .title("Name")
        .text(
            current_user
                .clone()
                .or_else(|| std::env::var("USER").ok())
                .unwrap_or_default(),
        )
        .build();
    let pw = adw::PasswordEntryRow::builder()
        .title("New password")
        .build();
    let again = adw::PasswordEntryRow::builder().title("Again").build();
    let set_pw = gtk::Button::builder()
        .label("Set password")
        .valign(gtk::Align::Center)
        .build();
    login.add(&user);
    login.add(&pw);
    login.add(&again);
    login.set_header_suffix(Some(&set_pw));
    page.add(&login);
    // Whether the server answered when last asked; the connect row depends on it.
    let running = Rc::new(std::cell::Cell::new(running));
    let show_connect = {
        let (how, dir, direct, running) =
            (how.clone(), dir.clone(), direct.clone(), running.clone());
        move || {
            let password_set = PasswordFile::load(&dir.join("passwd")).is_ok();
            let (t, s) = connect_text(direct.is_active(), password_set, running.get());
            how.set_title(&t);
            how.set_subtitle(&s);
        }
    };
    {
        let (dir, toast, user, pw, again) = (
            dir.clone(),
            toast.clone(),
            user.clone(),
            pw.clone(),
            again.clone(),
        );
        let show_connect = show_connect.clone();
        set_pw.connect_clicked(move |_| {
            let (a, b) = (pw.text(), again.text());
            let msg = if a.is_empty() {
                "Type the new password first".to_string()
            } else if a != b {
                "The two passwords differ".to_string()
            } else {
                match PasswordFile::create(user.text().trim(), a.as_bytes())
                    .and_then(|p| p.save(&dir.join("passwd")))
                {
                    Ok(()) => {
                        pw.set_text("");
                        again.set_text("");
                        show_connect();
                        "Password set; it applies at the next login".to_string()
                    }
                    Err(e) => format!("{e:#}"),
                }
            };
            toast.add_toast(adw::Toast::new(&msg));
        });
    }

    // Save.
    let save = gtk::Button::builder()
        .label("Save")
        .css_classes(["suggested-action"])
        .build();
    let header = adw::HeaderBar::new();
    header.pack_end(&save);
    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    toast.set_child(Some(&page));
    view.set_content(Some(&toast));

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Ennyn-vnc")
        .default_width(560)
        .default_height(720)
        .content(&view)
        .build();
    window.set_widget_name("settings");

    let original = Rc::new(RefCell::new(settings));
    let fw_after_save = fw_refresh.clone();
    save.connect_clicked(move |_| {
        let mut cfg = match ConfigFile::load(&dir) {
            Ok(c) => c,
            Err(e) => {
                toast.add_toast(adw::Toast::new(&format!("{e:#}")));
                return;
            }
        };
        let old = original.borrow();
        let name_text = name.text().trim().to_string();
        cfg.set_str(
            "name",
            (!name_text.is_empty()).then_some(name_text.as_str()),
        );
        let virt = virtual_display.text().trim().to_string();
        if !virt.is_empty()
            && let Err(e) = ennyn_vnc::backend::virtual_output::parse_size(&virt)
        {
            toast.add_toast(adw::Toast::new(&format!("{e:#}")));
            return;
        }
        cfg.set_str(
            "virtual_display",
            (!virt.is_empty()).then_some(virt.as_str()),
        );
        let output = (monitor.selected() as usize)
            .checked_sub(1)
            .and_then(|i| monitor_names.get(i).cloned());
        cfg.set_str("output", output.as_deref());
        cfg.set_bool("input", input.is_active(), true);
        cfg.set_bool("clipboard", clipboard.is_active(), true);
        cfg.set_bool("approve", approve.is_active(), false);
        cfg.set_bool("view_only", view_only.is_active(), false);
        cfg.set_bool("bonjour", bonjour.is_active(), true);
        cfg.set_bool("encrypt", encrypt.is_active(), false);
        // Leave a hand-written list alone unless the switch changed.
        if direct.is_active() != !old.rfb_listen.is_empty() {
            let list = if direct.is_active() {
                vec![DIRECT.to_string()]
            } else {
                Vec::new()
            };
            cfg.set_list("rfb_listen", &list);
        }
        if let Err(e) = cfg.save(&dir) {
            toast.add_toast(adw::Toast::new(&format!("Not saved: {e:#}")));
            return;
        }
        let new = match Settings::load(&dir) {
            Ok(s) => s,
            Err(e) => {
                toast.add_toast(adw::Toast::new(&format!("{e:#}")));
                return;
            }
        };
        let needs_restart = {
            let mut a = new_compare(&old);
            let b = new_compare(&new);
            a.0 = b.0.clone();
            a != b
        };
        // Only a changed monitor is sent: switching restarts every viewer's capture and
        // would undo a monitor picked with `ennyn-vnc output`.
        let output_changed = new.output != old.output;
        let output = new.output.clone();
        drop(old);
        *original.borrow_mut() = new;
        fw_after_save();
        // The monitor applies at once; everything else needs the server restarted, which
        // happens here unless a viewer would be cut off. All of it waits on the server, so
        // off the UI thread.
        let (dir2, toast2, running2, show_connect2) = (
            dir.clone(),
            toast.clone(),
            running.clone(),
            show_connect.clone(),
        );
        let apply = move |dir2: &Path| -> anyhow::Result<Applied> {
            let Some(status) = crate::tray::fetch(dir2) else {
                start_server(dir2)?;
                return Ok(Applied::Started);
            };
            if output_changed {
                let _ = control::request_timeout(
                    dir2,
                    &Request::SetOutput { name: output },
                    std::time::Duration::from_secs(3),
                );
            }
            if !needs_restart {
                return Ok(Applied::Saved);
            }
            if !status.viewers.is_empty() {
                return Ok(Applied::WaitingForViewers);
            }
            systemctl(&["restart", "ennyn-vnc"])?;
            wait_until_running(dir2)?;
            Ok(Applied::Restarted)
        };
        off_ui(
            move || {
                let r = apply(&dir2);
                (r, crate::tray::fetch(&dir2).is_some())
            },
            move |(r, now_running)| {
                running2.set(now_running);
                show_connect2();
                match r {
                    Ok(Applied::WaitingForViewers) => {
                        let t = adw::Toast::builder()
                            .title("Saved. A viewer is connected: restart the server to apply")
                            .button_label("Restart")
                            .timeout(0)
                            .build();
                        t.connect_button_clicked(|_| {
                            std::thread::spawn(|| {
                                let _ = systemctl(&["restart", "ennyn-vnc"]);
                            });
                        });
                        toast2.add_toast(t);
                    }
                    Ok(Applied::Started) => toast2.add_toast(adw::Toast::new(
                        "Saved. Ennyn-vnc is running and starts with each session",
                    )),
                    Ok(Applied::Saved) => toast2.add_toast(adw::Toast::new("Saved")),
                    Ok(Applied::Restarted) => {
                        toast2.add_toast(adw::Toast::new("Saved and applied"))
                    }
                    Err(e) => {
                        let t = adw::Toast::builder()
                            .title(format!("Saved, but {e:#}"))
                            .timeout(0)
                            .build();
                        toast2.add_toast(t);
                    }
                }
            },
        );
    });
    Ok(window)
}

/// What Save did to the server.
enum Applied {
    /// It was not running; now it runs and starts with the session.
    Started,
    /// Nothing that needs a restart changed.
    Saved,
    Restarted,
    /// A restart would cut off connected viewers, so it is left to the person.
    WaitingForViewers,
}

/// The settings that need a restart, with the monitor first (it does not).
type Compared = (
    Option<String>,
    Option<String>,
    bool,
    bool,
    bool,
    bool,
    bool,
    bool,
    Vec<std::net::SocketAddr>,
    Option<String>,
);

fn new_compare(s: &Settings) -> Compared {
    (
        s.output.clone(),
        s.name.clone(),
        s.input,
        s.clipboard,
        s.approve,
        s.view_only,
        s.bonjour,
        s.encrypt,
        s.rfb_listen.clone(),
        s.virtual_display.clone(),
    )
}
