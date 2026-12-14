//! Bonjour advertisement of the direct RFB listener (`rfb_listen`) through Avahi's D-Bus
//! API, so the machine shows up in Finder's Network list with a Share Screen button. The
//! record points at the listener's port; the SSH tunnel is never advertised, since Finder
//! connects straight to the advertised host and port (FINDINGS section 7).

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use tracing::{debug, info, warn};
use zbus::OwnedObjectPath;
use zbus::Proxy;

pub const SERVICE_TYPE: &str = "_rfb._tcp";

const AVAHI: &str = "org.freedesktop.Avahi";
const SERVER: &str = "org.freedesktop.Avahi.Server";
const ENTRY_GROUP: &str = "org.freedesktop.Avahi.EntryGroup";
/// Avahi's "any" value for interface and protocol.
const UNSPEC: i32 = -1;
const PROTO_INET: i32 = 0;
const PROTO_INET6: i32 = 1;
/// EntryGroup states.
const ESTABLISHED: i32 = 2;
const COLLISION: i32 = 3;
const FAILURE: i32 = 4;
/// How often to look for Avahi again when it is missing or went away.
const RETRY: Duration = Duration::from_secs(30);

/// Where to publish: an Avahi interface index and protocol, each possibly `UNSPEC`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target {
    pub interface: i32,
    pub protocol: i32,
}

/// What to advertise for these listen addresses: the port and the interfaces. Loopback
/// addresses are skipped, so `None` means nothing a Mac could reach. Addresses on another
/// port than the first reachable one are left out (one name can carry one port).
pub fn plan(
    listen: &[SocketAddr],
    interface_of: impl Fn(IpAddr) -> Option<u32>,
) -> Option<(u16, Vec<Target>)> {
    let reachable: Vec<_> = listen.iter().filter(|a| !a.ip().is_loopback()).collect();
    let port = reachable.first()?.port();
    let mut targets = Vec::new();
    for a in reachable.iter().filter(|a| a.port() == port) {
        let ip = a.ip();
        let protocol = match ip {
            // `[::]` also takes IPv4 (see config); `0.0.0.0` only IPv4.
            IpAddr::V6(v6) if v6.is_unspecified() => UNSPEC,
            IpAddr::V6(_) => PROTO_INET6,
            IpAddr::V4(_) => PROTO_INET,
        };
        let interface = if ip.is_unspecified() {
            UNSPEC
        } else {
            match interface_of(ip).and_then(|i| i32::try_from(i).ok()) {
                Some(i) => i,
                None => {
                    debug!(%ip, "no interface holds this address; not advertising it");
                    continue;
                }
            }
        };
        let t = Target {
            interface,
            protocol,
        };
        if !targets.contains(&t) {
            targets.push(t);
        }
    }
    // An "any interface" entry overlaps the others, and Avahi refuses the same name twice on
    // one interface: keep only the wide entries, merged into one when both families appear.
    let wide: Vec<_> = targets
        .iter()
        .filter(|t| t.interface == UNSPEC)
        .map(|t| t.protocol)
        .collect();
    if !wide.is_empty() {
        let protocol = if wide.contains(&UNSPEC)
            || (wide.contains(&PROTO_INET) && wide.contains(&PROTO_INET6))
        {
            UNSPEC
        } else {
            wide[0]
        };
        targets = vec![Target {
            interface: UNSPEC,
            protocol,
        }];
    }
    (!targets.is_empty()).then_some((port, targets))
}

/// The index of the network interface that holds `ip`, if any.
pub fn interface_of(ip: IpAddr) -> Option<u32> {
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills `list` with a linked list we free below; each entry's fields
    // are valid until then, and `ifa_addr` points at a sockaddr of the family it names.
    unsafe {
        if libc::getifaddrs(&mut list) != 0 {
            return None;
        }
        let mut found = None;
        let mut cur = list;
        while !cur.is_null() {
            let ifa = &*cur;
            cur = ifa.ifa_next;
            if ifa.ifa_addr.is_null() {
                continue;
            }
            let addr = match i32::from((*ifa.ifa_addr).sa_family) {
                libc::AF_INET => {
                    let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                    IpAddr::from(sin.sin_addr.s_addr.to_ne_bytes())
                }
                libc::AF_INET6 => {
                    let sin6 = &*(ifa.ifa_addr as *const libc::sockaddr_in6);
                    IpAddr::from(sin6.sin6_addr.s6_addr)
                }
                _ => continue,
            };
            if addr == ip {
                let index = libc::if_nametoindex(ifa.ifa_name);
                if index != 0 {
                    found = Some(index);
                    break;
                }
            }
        }
        libc::freeifaddrs(list);
        found
    }
}

/// Keeps `name` advertised until the task is dropped. Waits for Avahi when it is missing and
/// publishes again when it restarts. Never fails: without Avahi there is just no record.
pub async fn advertise(name: String, port: u16, targets: Vec<Target>) {
    let mut warned = false;
    loop {
        match publish(&name, port, &targets).await {
            Ok(()) => info!("Avahi went away; will advertise again when it is back"),
            Err(e) if !warned => {
                warn!(
                    "not advertised with Bonjour: {e:#}; Screen Sharing can still connect \
                     to the address, and this is tried again every {}s",
                    RETRY.as_secs()
                );
                warned = true;
            }
            Err(e) => debug!("Bonjour advertisement failed again: {e:#}"),
        }
        tokio::time::sleep(RETRY).await;
    }
}

/// Publishes until Avahi leaves the bus (Ok) or something fails (Err).
async fn publish(name: &str, port: u16, targets: &[Target]) -> Result<()> {
    let conn = zbus::Connection::system()
        .await
        .context("connecting to the system bus")?;
    let dbus = zbus::fdo::DBusProxy::new(&conn).await?;
    let mut owner = dbus
        .receive_name_owner_changed_with_args(&[(0, AVAHI)])
        .await?;
    let server = Proxy::new(&conn, AVAHI, "/", SERVER).await?;
    let path: OwnedObjectPath = server
        .call("EntryGroupNew", &())
        .await
        .context("asking Avahi for an entry group")?;
    let group = Proxy::new(&conn, AVAHI, path, ENTRY_GROUP).await?;
    let mut states = group.receive_signal("StateChanged").await?;

    let mut name = name.to_string();
    add_unique(&server, &group, &mut name, port, targets).await?;
    loop {
        tokio::select! {
            msg = states.next() => {
                let Some(msg) = msg else { return Ok(()) };
                let (state, error): (i32, String) = msg.body().deserialize()?;
                match state {
                    ESTABLISHED => info!(%name, port, "advertised with Bonjour ({SERVICE_TYPE})"),
                    COLLISION => {
                        info!(taken = %name, "Bonjour name in use on the network");
                        name = alternative(&server, &name).await?;
                        group.call::<_, _, ()>("Reset", &()).await?;
                        add_unique(&server, &group, &mut name, port, targets).await?;
                    }
                    FAILURE => bail!("Avahi could not publish {name:?}: {error}"),
                    _ => {}
                }
            }
            change = owner.next() => {
                let Some(change) = change else { return Ok(()) };
                if change.args()?.new_owner().is_none() {
                    return Ok(());
                }
            }
        }
    }
}

async fn alternative(server: &Proxy<'_>, name: &str) -> Result<String> {
    Ok(server.call("GetAlternativeServiceName", &(name,)).await?)
}

/// Adds the service, moving to Avahi's next alternative name ("desk #2") while another
/// program on this machine already has the name (Avahi refuses that at once, rather than
/// with a COLLISION state as for one elsewhere on the network).
async fn add_unique(
    server: &Proxy<'_>,
    group: &Proxy<'_>,
    name: &mut String,
    port: u16,
    targets: &[Target],
) -> Result<()> {
    for _ in 0..20 {
        match add(group, name, port, targets).await {
            Err(e) if is_local_collision(&e) => {
                let next = alternative(server, name).await?;
                info!(taken = %name, using = %next, "Bonjour name in use on this machine");
                *name = next;
                group.call::<_, _, ()>("Reset", &()).await?;
            }
            r => return r,
        }
    }
    bail!("no free Bonjour name near {name:?}")
}

fn is_local_collision(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        matches!(c.downcast_ref::<zbus::Error>(),
            Some(zbus::Error::MethodError(n, _, _)) if n.as_str() == "org.freedesktop.Avahi.CollisionError")
    })
}

async fn add(group: &Proxy<'_>, name: &str, port: u16, targets: &[Target]) -> Result<()> {
    for t in targets {
        let txt: Vec<Vec<u8>> = Vec::new();
        group
            .call::<_, _, ()>(
                "AddService",
                &(
                    t.interface,
                    t.protocol,
                    0u32,
                    name,
                    SERVICE_TYPE,
                    "",
                    "",
                    port,
                    txt,
                ),
            )
            .await
            .with_context(|| format!("adding {name:?} to Avahi"))?;
    }
    group.call::<_, _, ()>("Commit", &()).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addrs(list: &[&str]) -> Vec<SocketAddr> {
        list.iter().map(|a| a.parse().unwrap()).collect()
    }

    fn eth(ip: IpAddr) -> Option<u32> {
        match ip.to_string().as_str() {
            "192.168.1.5" => Some(2),
            "100.64.0.7" | "fd7a::7" => Some(5),
            _ => None,
        }
    }

    const fn t(interface: i32, protocol: i32) -> Target {
        Target {
            interface,
            protocol,
        }
    }

    #[test]
    fn loopback_only_is_not_advertised() {
        assert_eq!(plan(&addrs(&["127.0.0.2:5900", "[::1]:5900"]), eth), None);
        assert_eq!(plan(&[], eth), None);
    }

    #[test]
    fn wildcards_advertise_everywhere() {
        assert_eq!(
            plan(&addrs(&["0.0.0.0:5900"]), eth),
            Some((5900, vec![t(UNSPEC, PROTO_INET)]))
        );
        assert_eq!(
            plan(&addrs(&["[::]:5901"]), eth),
            Some((5901, vec![t(UNSPEC, UNSPEC)]))
        );
        assert_eq!(
            plan(&addrs(&["0.0.0.0:5900", "100.64.0.7:5900"]), eth),
            Some((5900, vec![t(UNSPEC, PROTO_INET)]))
        );
    }

    #[test]
    fn specific_addresses_advertise_on_their_interface() {
        assert_eq!(
            plan(
                &addrs(&[
                    "127.0.0.1:5900",
                    "100.64.0.7:5900",
                    "[fd7a::7]:5900",
                    "192.168.1.5:5900"
                ]),
                eth
            ),
            Some((
                5900,
                vec![t(5, PROTO_INET), t(5, PROTO_INET6), t(2, PROTO_INET)]
            ))
        );
    }

    #[test]
    fn other_ports_and_unknown_addresses_are_left_out() {
        assert_eq!(
            plan(&addrs(&["192.168.1.5:5900", "100.64.0.7:5999"]), eth),
            Some((5900, vec![t(2, PROTO_INET)]))
        );
        assert_eq!(plan(&addrs(&["10.9.9.9:5900"]), eth), None);
    }

    #[test]
    fn finds_the_loopback_interface() {
        assert!(interface_of("127.0.0.1".parse().unwrap()).is_some());
        assert_eq!(interface_of("192.0.2.1".parse().unwrap()), None);
    }
}
