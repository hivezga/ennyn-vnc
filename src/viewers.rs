//! Who is connected right now, for `ennyn-vnc status`, the tray and approvals. A session joins
//! after it logs in and leaves when it ends; it can be told to disconnect.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewerInfo {
    pub id: u64,
    /// Address the viewer connects from (127.0.0.1 through the SSH tunnel).
    pub peer: String,
    pub user: String,
    /// Unix time the session started.
    pub since: u64,
}

struct Entry {
    info: ViewerInfo,
    kick: Arc<Notify>,
}

#[derive(Default)]
pub struct Viewers {
    list: Mutex<Vec<Entry>>,
}

/// A session's place in the list; leaving happens on drop.
pub struct Membership {
    viewers: Arc<Viewers>,
    id: u64,
    /// Fires when someone asks this viewer to be disconnected.
    pub kicked: Arc<Notify>,
}

impl Viewers {
    pub fn join(self: &Arc<Self>, id: u64, peer: SocketAddr, user: &str) -> Membership {
        let kick = Arc::new(Notify::new());
        let since = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let ip = crate::rfb::session::canonical_ip(peer.ip());
        self.list.lock().unwrap().push(Entry {
            info: ViewerInfo {
                id,
                peer: ip.to_string(),
                user: user.to_string(),
                since,
            },
            kick: kick.clone(),
        });
        Membership {
            viewers: self.clone(),
            id,
            kicked: kick,
        }
    }

    pub fn list(&self) -> Vec<ViewerInfo> {
        self.list
            .lock()
            .unwrap()
            .iter()
            .map(|e| e.info.clone())
            .collect()
    }

    /// Disconnects viewer `id`, or everyone; returns how many were told.
    pub fn kick(&self, id: Option<u64>) -> usize {
        let list = self.list.lock().unwrap();
        let mut n = 0;
        for e in list.iter().filter(|e| id.is_none_or(|id| e.info.id == id)) {
            e.kick.notify_one();
            n += 1;
        }
        n
    }
}

impl Drop for Membership {
    fn drop(&mut self) {
        self.viewers
            .list
            .lock()
            .unwrap()
            .retain(|e| e.info.id != self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn join_list_kick_leave() {
        let v = Arc::new(Viewers::default());
        let a = v.join(1, "[::ffff:192.168.1.9]:4000".parse().unwrap(), "ana");
        let b = v.join(2, "127.0.0.1:4001".parse().unwrap(), "ben");
        let list = v.list();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].peer, "192.168.1.9");
        assert_eq!(v.kick(Some(2)), 1);
        b.kicked.notified().await;
        drop(b);
        assert_eq!(v.list().len(), 1);
        assert_eq!(v.kick(None), 1);
        a.kicked.notified().await;
        drop(a);
        assert!(v.list().is_empty());
    }
}
