//! Asking the person at the machine before a viewer gets in (`approve = true`). After a
//! correct password the login waits for an answer: from a desktop notification with Allow,
//! View only and Deny buttons, or from `ennyn-vnc approve`/`deny` and the tray. No answer
//! within APPROVAL_TIMEOUT counts as Deny.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use tracing::{debug, info, warn};

pub const APPROVAL_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Control,
    ViewOnly,
    Deny,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pending {
    pub id: u64,
    pub user: String,
    pub peer: String,
}

/// Login requests waiting for an answer.
#[derive(Default)]
pub struct Approvals {
    waiting: Mutex<HashMap<u64, (Pending, oneshot::Sender<Answer>)>>,
    next: Mutex<u64>,
    /// Show desktop notifications (off in tests).
    notifications: bool,
}

impl Approvals {
    /// Requests also show a desktop notification with buttons.
    pub fn with_notifications() -> Self {
        Self {
            notifications: true,
            ..Self::default()
        }
    }

    pub fn pending(&self) -> Vec<Pending> {
        let mut v: Vec<Pending> = self
            .waiting
            .lock()
            .unwrap()
            .values()
            .map(|(p, _)| p.clone())
            .collect();
        v.sort_by_key(|p| p.id);
        v
    }

    /// Answers request `id`; false if it is no longer waiting.
    pub fn answer(&self, id: u64, answer: Answer) -> bool {
        match self.waiting.lock().unwrap().remove(&id) {
            Some((_, tx)) => tx.send(answer).is_ok(),
            None => false,
        }
    }

    /// Waits for someone to answer a login by `user` from `peer`, showing a notification.
    pub async fn ask(self: &Arc<Self>, user: &str, peer: Option<IpAddr>) -> Answer {
        let id = {
            let mut n = self.next.lock().unwrap();
            *n += 1;
            *n
        };
        let peer = peer.map_or_else(|| "unknown address".into(), |p| p.to_string());
        let (tx, rx) = oneshot::channel();
        let pending = Pending {
            id,
            user: user.to_string(),
            peer: peer.clone(),
        };
        self.waiting.lock().unwrap().insert(id, (pending, tx));
        info!(id, %user, %peer, "waiting for the person at this computer to allow the viewer");
        // However the wait ends (answer, timeout, or the login being dropped), the request
        // leaves the list.
        let _listed = Unlist(self, id);
        let me = self.clone();
        let (user_s, peer_s) = (user.to_string(), peer.clone());
        let notice = AbortOnDrop(tokio::spawn(async move {
            if !me.notifications {
                return;
            }
            if let Err(e) = notify(&me, id, &user_s, &peer_s).await {
                warn!(
                    "could not show the approval notification ({e:#}); answer with \
                     `ennyn-vnc approve {id}` or `ennyn-vnc deny {id}`"
                );
            }
        }));
        let answer = match tokio::time::timeout(APPROVAL_TIMEOUT, rx).await {
            Ok(Ok(a)) => a,
            _ => {
                self.waiting.lock().unwrap().remove(&id);
                info!(id, "no answer in time; the viewer is refused");
                Answer::Deny
            }
        };
        drop(notice);
        info!(id, ?answer, "viewer answered");
        answer
    }
}

/// Stops the notification task (closing the notification) however the wait ends,
/// including when the login is dropped because the viewer left.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct Unlist<'a>(&'a Approvals, u64);

impl Drop for Unlist<'_> {
    fn drop(&mut self) {
        self.0.waiting.lock().unwrap().remove(&self.1);
    }
}

/// Shows a notification with buttons and passes the clicked one on to `approvals`. Runs
/// until the request is answered (the caller aborts it then).
async fn notify(approvals: &Approvals, id: u64, user: &str, peer: &str) -> anyhow::Result<()> {
    use zbus::Variant;
    let conn = zbus::Connection::session().await?;
    let proxy = zbus::Proxy::new(
        &conn,
        "org.freedesktop.Notifications",
        "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications",
    )
    .await?;
    let mut actions = proxy.receive_signal("ActionInvoked").await?;
    let mut closed = proxy.receive_signal("NotificationClosed").await?;
    let mut hints: HashMap<&str, Variant> = HashMap::new();
    hints.insert("urgency", Variant::new(2u8));
    hints.insert("resident", Variant::new(true));
    hints.insert("desktop-entry", Variant::new("io.github.hivezga.EnnynVnc"));
    let body = format!("{user} wants to see and control this screen from {peer}.");
    let note: u32 = proxy
        .call(
            "Notify",
            &(
                "Ennyn-vnc",
                0u32,
                "preferences-desktop-remote-desktop",
                "Allow a Screen Sharing viewer?",
                body.as_str(),
                vec!["allow", "Allow", "view", "View only", "deny", "Deny"],
                hints,
                (APPROVAL_TIMEOUT.as_millis() as i32),
            ),
        )
        .await?;
    debug!(note, "approval notification shown");
    let close = || {
        let proxy = proxy.clone();
        async move {
            let _ = proxy.call::<_, _, ()>("CloseNotification", &(note,)).await;
        }
    };
    let guard = CloseOnDrop(Some(Box::pin(close())));
    loop {
        tokio::select! {
            Some(msg) = actions.next() => {
                let Ok((n, key)) = msg.body().deserialize::<(u32, String)>() else { continue };
                if n != note {
                    continue;
                }
                // Only the buttons answer. "default" (a click on the notification itself,
                // which some daemons send when it is clicked away) must not let anyone in.
                let answer = match key.as_str() {
                    "allow" => Answer::Control,
                    "view" => Answer::ViewOnly,
                    "deny" => Answer::Deny,
                    _ => continue,
                };
                approvals.answer(id, answer);
                drop(guard);
                return Ok(());
            }
            Some(msg) = closed.next() => {
                let Ok((n, _reason)) = msg.body().deserialize::<(u32, u32)>() else { continue };
                if n == note {
                    // Dismissed without a choice: leave it to the timeout, the tray or the CLI.
                    std::future::pending::<()>().await;
                }
            }
        }
    }
}

/// Closes the notification when the wait ends for any reason.
struct CloseOnDrop(Option<std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>>);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        if let Some(f) = self.0.take()
            && let Ok(rt) = tokio::runtime::Handle::try_current()
        {
            rt.spawn(f);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn answered_from_elsewhere_or_timed_out() {
        let a = Arc::new(Approvals::default());
        let asker = {
            let a = a.clone();
            tokio::spawn(async move { a.ask("ana", None).await })
        };
        while a.pending().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let id = a.pending()[0].id;
        assert!(a.answer(id, Answer::ViewOnly));
        assert_eq!(asker.await.unwrap(), Answer::ViewOnly);
        assert!(a.pending().is_empty());
        assert!(!a.answer(id, Answer::Control), "already answered");
    }

    #[tokio::test]
    async fn an_abandoned_request_leaves_the_list() {
        let a = Arc::new(Approvals::default());
        let asker = {
            let a = a.clone();
            tokio::spawn(async move { a.ask("cy", None).await })
        };
        while a.pending().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        asker.abort();
        let _ = asker.await;
        assert!(a.pending().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn no_answer_is_deny() {
        let a = Arc::new(Approvals::default());
        assert_eq!(a.ask("ben", None).await, Answer::Deny);
        assert!(a.pending().is_empty());
    }
}
