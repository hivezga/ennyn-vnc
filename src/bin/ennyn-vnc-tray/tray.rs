//! The tray icon: what the server is doing, who is connected or waiting, and quick actions.
//! Everything goes through the server's control socket; the icon is drawn here so it needs
//! no icon theme.

use std::path::PathBuf;
use std::time::Duration;

use ennyn_vnc::approval::Answer;
use ennyn_vnc::control::{self, Reply, Request, Status};
use ksni::menu::{RadioGroup, RadioItem, StandardItem, SubMenu};
use ksni::{Icon, MenuItem, ToolTip};

/// How long the tray waits for the server; menu callbacks run on the tray's D-Bus thread.
const QUICK: Duration = Duration::from_secs(2);

/// Requests from the tray to the GTK side.
pub enum Ui {
    Settings,
    Quit,
}

pub struct EnnynTray {
    pub dir: PathBuf,
    /// `None` while the server is not running.
    pub status: Option<Status>,
    pub ui: async_channel::Sender<Ui>,
    /// The last error from an action, shown at the top of the menu until the next refresh.
    pub note: Option<String>,
}

/// Asks the server how it is doing; `None` when it does not answer.
pub fn fetch(dir: &std::path::Path) -> Option<Status> {
    match control::request_timeout(dir, &Request::Status, QUICK) {
        Ok(Reply::Status(s)) => Some(s),
        _ => None,
    }
}

impl EnnynTray {
    fn act(&mut self, req: Request) {
        self.note = match control::request_timeout(&self.dir, &req, QUICK) {
            Ok(Reply::Error(e)) => Some(e),
            Err(e) => Some(format!("{e:#}")),
            Ok(_) => None,
        };
        self.status = fetch(&self.dir);
    }

    fn summary(&self) -> String {
        match &self.status {
            None => "Server not running".into(),
            Some(s) => {
                let sharing = match (&s.output, s.monitors.iter().find(|m| m.focused)) {
                    (Some(o), _) => o.clone(),
                    (None, Some(f)) if s.monitors.len() > 1 => {
                        format!("focused monitor ({})", f.name)
                    }
                    (None, _) => s
                        .monitors
                        .first()
                        .map_or_else(|| "test pattern".into(), |m| m.name.clone()),
                };
                let viewers = match s.viewers.len() {
                    0 => "no viewers".to_string(),
                    1 => "1 viewer".to_string(),
                    n => format!("{n} viewers"),
                };
                format!("Sharing {sharing}, {viewers}")
            }
        }
    }
}

/// Restarts the server in the background; the status poll shows the result.
fn restart_server() {
    std::thread::spawn(|| {
        match std::process::Command::new("systemctl")
            .args(["--user", "restart", "ennyn-vnc"])
            .status()
        {
            Ok(s) if s.success() => {}
            Ok(_) => tracing::warn!("could not restart: is the ennyn-vnc user service installed?"),
            Err(e) => tracing::warn!("could not run systemctl: {e}"),
        }
    });
}

impl ksni::Tray for EnnynTray {
    fn id(&self) -> String {
        "ennyn-vnc".into()
    }

    fn title(&self) -> String {
        "Ennyn-vnc".into()
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        let state = match &self.status {
            None => IconState::Off,
            Some(s) if !s.waiting.is_empty() => IconState::Waiting,
            Some(s) if !s.viewers.is_empty() => IconState::Viewing,
            Some(_) => IconState::Idle,
        };
        [22, 32, 44, 64]
            .iter()
            .map(|&n| draw_icon(n, state))
            .collect()
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: "Ennyn-vnc".into(),
            description: self.summary(),
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.ui.try_send(Ui::Settings);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let mut items: Vec<MenuItem<Self>> = Vec::new();
        let label = |text: String| -> MenuItem<Self> {
            StandardItem {
                label: text,
                enabled: false,
                ..Default::default()
            }
            .into()
        };
        if let Some(n) = &self.note {
            items.push(label(format!("⚠ {n}")));
        }
        items.push(label(self.summary()));
        if let Some(s) = &self.status {
            for w in &s.waiting {
                let id = w.id;
                let answer = |text: &str, a: Answer| -> MenuItem<Self> {
                    StandardItem {
                        label: text.into(),
                        activate: Box::new(move |t: &mut Self| {
                            t.act(Request::Answer { id, answer: a })
                        }),
                        ..Default::default()
                    }
                    .into()
                };
                items.push(
                    SubMenu {
                        label: format!("{} from {} is waiting", w.user, w.peer),
                        submenu: vec![
                            answer("Allow", Answer::Control),
                            answer("View only", Answer::ViewOnly),
                            answer("Deny", Answer::Deny),
                        ],
                        ..Default::default()
                    }
                    .into(),
                );
            }
            for v in &s.viewers {
                let id = v.id;
                items.push(
                    SubMenu {
                        label: format!("{} from {}", v.user, v.peer),
                        submenu: vec![
                            StandardItem {
                                label: "Disconnect".into(),
                                activate: Box::new(move |t: &mut Self| {
                                    t.act(Request::Disconnect { id: Some(id) })
                                }),
                                ..Default::default()
                            }
                            .into(),
                        ],
                        ..Default::default()
                    }
                    .into(),
                );
            }
            if s.monitors.len() > 1 {
                let mut options = vec![RadioItem {
                    label: "The focused monitor".into(),
                    ..Default::default()
                }];
                let names: Vec<String> = s.monitors.iter().map(|m| m.name.clone()).collect();
                options.extend(s.monitors.iter().map(|m| RadioItem {
                    label: format!("{} ({}×{})", m.name, m.width, m.height),
                    ..Default::default()
                }));
                let selected = s
                    .output
                    .as_ref()
                    .and_then(|o| names.iter().position(|n| n == o))
                    .map_or(0, |i| i + 1);
                items.push(
                    SubMenu {
                        label: "Shared monitor".into(),
                        submenu: vec![
                            RadioGroup {
                                selected,
                                select: Box::new(move |t: &mut Self, i| {
                                    let name = i.checked_sub(1).map(|i| names[i].clone());
                                    t.act(Request::SetOutput { name });
                                }),
                                options,
                            }
                            .into(),
                        ],
                        ..Default::default()
                    }
                    .into(),
                );
            }
            if !s.viewers.is_empty() {
                items.push(
                    StandardItem {
                        label: "Disconnect everyone".into(),
                        activate: Box::new(|t: &mut Self| t.act(Request::Disconnect { id: None })),
                        ..Default::default()
                    }
                    .into(),
                );
            }
        }
        items.push(MenuItem::Separator);
        items.push(
            StandardItem {
                label: "Settings…".into(),
                activate: Box::new(|t: &mut Self| {
                    let _ = t.ui.try_send(Ui::Settings);
                }),
                ..Default::default()
            }
            .into(),
        );
        items.push(
            StandardItem {
                label: if self.status.is_some() {
                    "Restart the server".into()
                } else {
                    "Start the server".into()
                },
                activate: Box::new(|t: &mut Self| {
                    t.note = None;
                    restart_server();
                }),
                ..Default::default()
            }
            .into(),
        );
        items.push(
            StandardItem {
                label: "Quit the tray icon".into(),
                activate: Box::new(|t: &mut Self| {
                    let _ = t.ui.try_send(Ui::Quit);
                }),
                ..Default::default()
            }
            .into(),
        );
        items
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum IconState {
    Off,
    Idle,
    Viewing,
    Waiting,
}

/// A monitor outline with a stand; the screen is filled by state: empty (server off), grey
/// (idle), green (someone is watching), orange (someone is waiting for approval).
fn draw_icon(n: i32, state: IconState) -> Icon {
    let fill = match state {
        IconState::Off => None,
        IconState::Idle => Some([0xff, 0x9a, 0x9a, 0x9a]),
        IconState::Viewing => Some([0xff, 0x2e, 0xb8, 0x5c]),
        IconState::Waiting => Some([0xff, 0xf0, 0x8c, 0x1a]),
    };
    let ink = [0xff, 0xe8, 0xe8, 0xe8];
    let shade = [0x90, 0x20, 0x20, 0x20];
    let f = n as f32 / 22.0;
    let px = |v: f32| (v * f).round() as i32;
    let (l, r, t, b) = (px(2.0), n - px(2.0), px(3.0), px(16.0));
    let edge = px(1.6).max(1);
    let mut data = vec![0u8; (n * n * 4) as usize];
    let mut put = |x: i32, y: i32, c: [u8; 4]| {
        if (0..n).contains(&x) && (0..n).contains(&y) {
            let i = ((y * n + x) * 4) as usize;
            data[i..i + 4].copy_from_slice(&c);
        }
    };
    for y in 0..n {
        for x in 0..n {
            let in_screen = x >= l && x < r && y >= t && y < b;
            let border =
                in_screen && (x < l + edge || x >= r - edge || y < t + edge || y >= b - edge);
            let stand =
                (x >= n / 2 - px(1.0) && x < n / 2 + px(1.0).max(1) && y >= b && y < px(19.0))
                    || (x >= px(6.0) && x < n - px(6.0) && y >= px(19.0) && y < px(19.0) + edge);
            if border || stand {
                put(x, y, ink);
            } else if in_screen {
                put(x, y, fill.unwrap_or(shade));
            }
        }
    }
    Icon {
        width: n,
        height: n,
        data,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icons_have_the_right_size_and_differ_by_state() {
        let idle = draw_icon(22, IconState::Idle);
        assert_eq!(idle.data.len(), 22 * 22 * 4);
        assert_ne!(idle.data, draw_icon(22, IconState::Viewing).data);
        assert_eq!(draw_icon(64, IconState::Off).data.len(), 64 * 64 * 4);
    }
}
