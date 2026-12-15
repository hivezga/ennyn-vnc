//! `ennyn-vnc-tray`: a tray icon for the running ennyn-vnc server and a settings window.
//! Starting it again while it runs opens the settings window of the running one.

mod settings;
mod tray;

use std::path::PathBuf;
use std::time::Duration;

use adw::prelude::*;
use ksni::blocking::TrayMethods;

const APP_ID: &str = "io.github.hivezga.EnnynVnc";

fn main() -> gtk::glib::ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("ENNYN_LOG")
                .unwrap_or_else(|_| "info".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    let mut args = std::env::args().skip(1);
    let mut dir = None;
    let mut open_settings = false;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--config-dir" => dir = args.next().map(PathBuf::from),
            "--settings" => open_settings = true,
            "--version" => {
                println!("ennyn-vnc-tray {}", env!("CARGO_PKG_VERSION"));
                return gtk::glib::ExitCode::SUCCESS;
            }
            _ => {
                eprintln!("usage: ennyn-vnc-tray [--settings] [--config-dir DIR]");
                return gtk::glib::ExitCode::FAILURE;
            }
        }
    }
    let dir = match dir.map_or_else(ennyn_vnc::config::config_dir, Ok) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{e:#}");
            return gtk::glib::ExitCode::FAILURE;
        }
    };

    let app = adw::Application::builder().application_id(APP_ID).build();
    let first = std::cell::Cell::new(true);
    {
        let dir = dir.clone();
        app.connect_activate(move |app| {
            // The first activation is our own start; later ones come from starting the
            // program again, which means "show the settings".
            if first.replace(false) {
                start_tray(app, &dir);
                if !open_settings {
                    return;
                }
            }
            settings::open(app, &dir);
        });
    }
    app.run_with_args::<&str>(&[])
}

fn start_tray(app: &adw::Application, dir: &std::path::Path) {
    // Keep running with no window open.
    std::mem::forget(app.hold());
    let (tx, rx) = async_channel::unbounded();
    let tray = tray::EnnynTray {
        dir: dir.to_path_buf(),
        status: tray::fetch(dir),
        ui: tx,
        note: None,
    };
    let handle = match tray.spawn() {
        Ok(h) => h,
        Err(e) => {
            tracing::warn!(
                "no tray to show the icon in ({e}); on GNOME this needs the AppIndicator \
                 extension. Opening the settings instead"
            );
            settings::open(app, dir);
            return;
        }
    };
    // Refresh the status every two seconds.
    let poll_dir = dir.to_path_buf();
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_secs(2));
            let s = tray::fetch(&poll_dir);
            if handle
                .update(|t| {
                    t.status = s;
                })
                .is_none()
            {
                return;
            }
        }
    });
    let app = app.clone();
    let dir = dir.to_path_buf();
    gtk::glib::spawn_future_local(async move {
        while let Ok(msg) = rx.recv().await {
            match msg {
                tray::Ui::Settings => settings::open(&app, &dir),
                tray::Ui::Quit => {
                    app.quit();
                    break;
                }
            }
        }
    });
}
