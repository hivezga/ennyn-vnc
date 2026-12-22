//! Opening and closing Ennyn-vnc's ports in the system firewall (ufw or firewalld).
//!
//! Reading the rules needs no privileges; changing them runs the firewall's own tool as root
//! through `pkexec`, so the person at the machine types their password (a desktop prompt, or
//! the terminal when there is no desktop agent). All changes of one action run under a single
//! prompt. Rules are allowed only from the networks this machine is on (private, CGNAT and
//! unique-local ranges), never from anywhere.
//!
//! Ubuntu keeps ufw's rule files readable only by root. There, each Open or Close also reads
//! them back as root, and that copy stands for them until they change.

use std::collections::BTreeSet;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::config::Settings;

/// Comment ufw stores with the rules this module adds.
pub const COMMENT: &str = "ennyn-vnc";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Manager {
    Ufw,
    Firewalld,
}

impl fmt::Display for Manager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Manager::Ufw => "ufw",
            Manager::Firewalld => "firewalld",
        })
    }
}

/// A port Ennyn-vnc listens on from the network.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Port {
    pub port: u16,
    pub proto: &'static str,
}

impl fmt::Display for Port {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.port, self.proto)
    }
}

/// One firewall rule that lets traffic in to one of our ports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rule {
    pub port: Port,
    /// Source network, `None` for anywhere.
    pub from: Option<String>,
    /// The manager's own text for the rule, used to remove it.
    raw: String,
}

impl fmt::Display for Rule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.from {
            Some(net) => write!(f, "{} from {net}", self.port),
            None => write!(f, "{} from anywhere", self.port),
        }
    }
}

/// What the firewall looks like for our ports.
#[derive(Clone, Debug)]
pub struct Status {
    /// `None` when neither ufw nor firewalld is running.
    pub manager: Option<Manager>,
    pub ports: Vec<Port>,
    /// Rules that let traffic in to one of `ports`.
    pub rules: Vec<Rule>,
    /// Rules for ports these settings no longer need: ones Open added earlier, and any for
    /// the extra ports asked about. Close removes them too.
    pub leftover: Vec<Rule>,
    /// Whether `rules` is known: false when only root can read them and they changed since
    /// the last Open or Close (or there was none).
    pub known: bool,
}

impl Status {
    /// Ports with no rule letting anything in; all of them when the rules are not known.
    pub fn closed(&self) -> Vec<Port> {
        if !self.known {
            return self.ports.clone();
        }
        self.ports
            .iter()
            .copied()
            .filter(|p| !self.rules.iter().any(|r| r.port == *p))
            .collect()
    }

    pub fn all_open(&self) -> bool {
        self.closed().is_empty()
    }

    /// One line for the settings window or `ennyn-vnc firewall`.
    pub fn summary(&self) -> String {
        let Some(m) = self.manager else {
            return "Nothing to open: no firewall (ufw or firewalld) is on, so the ports are not \
                    blocked."
                .into();
        };
        let list = |ports: &[Port]| {
            ports
                .iter()
                .map(Port::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        };
        if !self.known {
            return format!(
                "{m} is on; only root can read its rules, so Open shows whether {} are open",
                list(&self.ports)
            );
        }
        let closed = self.closed();
        let mut text = if closed.is_empty() {
            format!("{m}: open ({})", list(&self.ports))
        } else if closed.len() == self.ports.len() {
            format!("{m}: closed ({})", list(&self.ports))
        } else {
            format!("{m}: partly open; closed: {}", list(&closed))
        };
        if !self.leftover.is_empty() {
            let ports: BTreeSet<Port> = self.leftover.iter().map(|r| r.port).collect();
            let ports: Vec<Port> = ports.into_iter().collect();
            text.push_str(&format!("; still open but not needed: {}", list(&ports)));
        }
        text
    }
}

/// The ports to open for these settings: SSH, each non-loopback direct listener, and mDNS when
/// Bonjour advertises a direct listener.
pub fn ports(s: &Settings) -> Vec<Port> {
    let mut ports = BTreeSet::new();
    if !s.ssh_listen.ip().is_loopback() {
        ports.insert(Port {
            port: s.ssh_listen.port(),
            proto: "tcp",
        });
    }
    let direct = s.rfb_listen.iter().filter(|a| !a.ip().is_loopback());
    for a in direct.clone() {
        ports.insert(Port {
            port: a.port(),
            proto: "tcp",
        });
    }
    if s.bonjour && direct.count() > 0 {
        ports.insert(Port {
            port: 5353,
            proto: "udp",
        });
    }
    ports.into_iter().collect()
}

/// The running firewall manager, if any.
pub fn detect() -> Option<Manager> {
    // ufw.service stays "active" on Ubuntu even with the firewall off; its own setting says.
    let ufw_on = std::fs::read_to_string("/etc/ufw/ufw.conf")
        .is_ok_and(|t| t.lines().any(|l| l.trim() == "ENABLED=yes"));
    if ufw_on {
        return Some(Manager::Ufw);
    }
    let firewalld = Command::new("systemctl")
        .args(["is-active", "--quiet", "firewalld"])
        .status()
        .is_ok_and(|st| st.success());
    firewalld.then_some(Manager::Firewalld)
}

pub fn status(s: &Settings) -> Result<Status> {
    status_with(s, &[])
}

/// [`status`], counting rules for the ports in `also` that `s` does not need as leftover:
/// the settings window passes the saved settings' ports while its switches differ.
pub fn status_with(s: &Settings, also: &[Port]) -> Result<Status> {
    let manager = detect();
    let ports = ports(s);
    let found = match manager {
        Some(Manager::Ufw) => ufw_rules_text().map(|t| {
            let mut other = parse_ufw(&t, also);
            other.extend(parse_ufw_ours(&t));
            (parse_ufw(&t, &ports), other)
        }),
        Some(Manager::Firewalld) => {
            let (list, rich) = firewalld_lists()?;
            let mut other = parse_firewalld(&list, &rich, also);
            other.extend(parse_firewalld_ours(&rich));
            Some((parse_firewalld(&list, &rich, &ports), other))
        }
        None => Some(Default::default()),
    };
    let known = found.is_some();
    let (rules, other) = found.unwrap_or_default();
    Ok(Status {
        manager,
        ports,
        leftover: leftover(&rules, other),
        rules,
        known,
    })
}

/// The rules in `other` that are not in `rules`, each once.
fn leftover(rules: &[Rule], other: Vec<Rule>) -> Vec<Rule> {
    let mut left: Vec<Rule> = Vec::new();
    for r in other {
        if !rules.iter().chain(&left).any(|x| x.raw == r.raw) {
            left.push(r);
        }
    }
    left
}

/// The commands that would open the closed ports to `networks`; nothing is run.
pub fn open_commands(st: &Status, networks: &[String]) -> Result<Vec<Vec<String>>> {
    let Some(m) = st.manager else {
        bail!("no firewall (ufw or firewalld) is running; nothing to open");
    };
    if networks.is_empty() {
        bail!("this machine is on no private network to allow connections from");
    }
    let closed = st.closed();
    let mut cmds = Vec::new();
    for p in &closed {
        for net in networks {
            cmds.push(match m {
                Manager::Ufw => argv(&[
                    "ufw",
                    "allow",
                    "from",
                    net,
                    "to",
                    "any",
                    "port",
                    &p.port.to_string(),
                    "proto",
                    p.proto,
                    "comment",
                    COMMENT,
                ]),
                Manager::Firewalld => argv(&[
                    "firewall-cmd",
                    "--permanent",
                    &format!("--add-rich-rule={}", rich_rule(net, *p)),
                ]),
            });
        }
    }
    if m == Manager::Firewalld && !cmds.is_empty() {
        cmds.push(argv(&["firewall-cmd", "--reload"]));
    }
    Ok(cmds)
}

/// The commands that would remove every rule letting traffic in to our ports, and the
/// leftover ones; nothing is run. `also` names the extra ports given to [`status_with`].
pub fn close_commands(st: &Status, also: &[Port]) -> Result<Vec<Vec<String>>> {
    let Some(m) = st.manager else {
        bail!("no firewall (ufw or firewalld) is running; nothing to close");
    };
    if m == Manager::Ufw && !st.known {
        // Only root can read the rules, so root also picks the ones to delete.
        let ports: Vec<Port> = st.ports.iter().chain(also).copied().collect();
        return Ok(vec![argv(&[
            "sh",
            "-c",
            &ufw_delete_script(&ports, &UFW_FILES),
        ])]);
    }
    let mut cmds: Vec<Vec<String>> = st
        .rules
        .iter()
        .chain(&st.leftover)
        .map(|r| match m {
            Manager::Ufw => {
                let mut v = argv(&["ufw", "delete"]);
                v.extend(r.raw.split_whitespace().map(str::to_string));
                v
            }
            Manager::Firewalld => argv(&["firewall-cmd", "--permanent", &r.raw]),
        })
        .collect();
    if m == Manager::Firewalld && !cmds.is_empty() {
        cmds.push(argv(&["firewall-cmd", "--reload"]));
    }
    Ok(cmds)
}

/// A script that deletes, as root, the ufw rules in `files` that [`parse_ufw`] would find
/// for `ports`, and every one with our comment. The rules are read before the first delete,
/// as ufw rewrites the files.
fn ufw_delete_script(ports: &[Port], files: &[&str]) -> String {
    let wanted: BTreeSet<String> = ports
        .iter()
        .flat_map(|p| [p.to_string(), format!("{}/any", p.port)])
        .collect();
    let wanted = wanted.into_iter().collect::<Vec<_>>().join("|");
    // `case` allows no empty pattern; no port is called "-".
    let wanted = if wanted.is_empty() { "-" } else { &wanted };
    let files = files
        .iter()
        .map(|f| shell_quote(f))
        .collect::<Vec<_>>()
        .join(" ");
    let ours = comment_field();
    format!(
        r#"rules=$(cat {files} 2>/dev/null)
printf '%s\n' "$rules" | while read -r a b c action proto port dst sport src dir rest; do
  [ "$a $b $c $action $sport $dir" = '### tuple ### allow any in' ] || continue
  case "$port/$proto" in
    {wanted}) ;;
    *) case " $rest " in *" {ours} "*) ;; *) continue ;; esac ;;
  esac
  case "$dst" in 0.0.0.0/0 | ::/0) dst=any ;; esac
  set -- allow from "$src" to "$dst" port "$port"
  [ "$proto" = any ] || set -- "$@" proto "$proto"
  ufw delete "$@" </dev/null || exit 1
done"#
    )
}

/// How ufw's rule files store [`COMMENT`].
fn comment_field() -> String {
    let hex: String = COMMENT.bytes().map(|b| format!("{b:02x}")).collect();
    format!("comment={hex}")
}

/// ufw's rule files, readable by root only on Ubuntu.
const UFW_FILES: [&str; 2] = ["/etc/ufw/user.rules", "/etc/ufw/user6.rules"];

/// Printed between the commands' output and the rule files read back as root.
const RULES_MARK: &str = "### ennyn-vnc: ufw rules ###";

/// Runs `cmds` as root under one password prompt. With ufw, it also reads ufw's rules back
/// as root and keeps them for [`status`].
pub fn run_as_root(cmds: &[Vec<String>]) -> Result<()> {
    if cmds.is_empty() {
        return Ok(());
    }
    let actions = cmds
        .iter()
        .map(|c| {
            c.iter()
                .map(|a| shell_quote(a))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<Vec<_>>()
        .join(" && ");
    let script = format!(
        "{actions}; rc=$?; echo '{RULES_MARK}'; cat {} 2>/dev/null; exit $rc",
        UFW_FILES.join(" ")
    );
    let out = Command::new("pkexec")
        .args(["/bin/sh", "-c", &script])
        .stdin(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .context("running pkexec (is polkit installed?)")?
        .wait_with_output()
        .context("waiting for pkexec")?;
    let err = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    if let Some((_, rules)) = stdout.split_once(RULES_MARK) {
        remember_ufw_rules(rules);
    }
    match out.status.code() {
        Some(0) => Ok(()),
        // pkexec found no polkit agent to ask for the password: started over SSH, say, or
        // outside the desktop session.
        Some(127) if err.contains("authentication agent") => bail!(
            "not changed: no password prompt can be shown here. Open Ennyn-vnc from the app \
             menu, or run `ennyn-vnc firewall open` in a terminal"
        ),
        // pkexec: 126 = the password prompt was dismissed or failed, 127 = not authorized.
        Some(126) | Some(127) => bail!("not changed: the password was not given"),
        _ => bail!(
            "the firewall command failed ({}): {}",
            out.status,
            err.trim()
        ),
    }
}

/// Opens the closed ports to this machine's networks.
pub fn open(s: &Settings) -> Result<Status> {
    let st = status(s)?;
    run_as_root(&open_commands(&st, &lan_networks())?)?;
    status(s)
}

/// Removes every rule that lets traffic in to our ports or to those in `also`, and the ones
/// Open added for other settings.
pub fn close(s: &Settings, also: &[Port]) -> Result<Status> {
    let st = status_with(s, also)?;
    run_as_root(&close_commands(&st, also)?)?;
    status_with(s, also)
}

fn argv(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| s.to_string()).collect()
}

fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=,@+".contains(c))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

fn rich_rule(net: &str, p: Port) -> String {
    let family = if net.contains(':') { "ipv6" } else { "ipv4" };
    format!(
        "rule family=\"{family}\" source address=\"{net}\" port port=\"{}\" protocol=\"{}\" accept",
        p.port, p.proto
    )
}

/// ufw's rules: its rule files when this user can read them, else the copy read as root at
/// the last Open or Close while the files are as they were then; `None` when neither.
fn ufw_rules_text() -> Option<String> {
    let mut text = String::new();
    for f in UFW_FILES {
        match std::fs::read_to_string(f) {
            Ok(t) => {
                text.push_str(&t);
                text.push('\n');
            }
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                return remembered_ufw_rules();
            }
            Err(_) => {}
        }
    }
    Some(text)
}

/// When ufw's rule files last changed, to tell whether a remembered copy still holds.
fn ufw_stamp() -> String {
    UFW_FILES
        .iter()
        .map(|f| {
            std::fs::metadata(f)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or_else(|| "-".to_string(), |d| d.as_nanos().to_string())
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn remembered_path() -> Option<std::path::PathBuf> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty())?;
    Some(std::path::Path::new(&runtime).join("ennyn-vnc/ufw-rules"))
}

fn remember_ufw_rules(rules: &str) {
    let Some(path) = remembered_path() else {
        return;
    };
    if let Some(d) = path.parent() {
        let _ = crate::config::ensure_dir(d);
    }
    let _ = crate::config::write_private(&path, format!("{}\n{rules}", ufw_stamp()).as_bytes());
}

fn remembered_ufw_rules() -> Option<String> {
    let text = std::fs::read_to_string(remembered_path()?).ok()?;
    let (stamp, rules) = text.split_once('\n')?;
    (stamp == ufw_stamp()).then(|| rules.to_string())
}

/// Picks our ports' allow rules out of ufw's `### tuple ###` lines.
fn parse_ufw(text: &str, ports: &[Port]) -> Vec<Rule> {
    let mut rules = Vec::new();
    for line in text.lines() {
        let Some(t) = line.strip_prefix("### tuple ### ") else {
            continue;
        };
        // allow PROTO DPORT DST SPORT SRC in [comment=HEX]
        let f: Vec<&str> = t.split_whitespace().collect();
        if f.len() < 7 || f[0] != "allow" || f[6] != "in" || f[4] != "any" {
            continue;
        }
        let Ok(port) = f[2].parse::<u16>() else {
            continue;
        };
        // "any" covers both protocols.
        let matching = ports
            .iter()
            .filter(|p| p.port == port && (f[1] == "any" || f[1] == p.proto));
        let anywhere = f[5] == "0.0.0.0/0" || f[5] == "::/0";
        let to = if f[3] == "0.0.0.0/0" || f[3] == "::/0" {
            "any".to_string()
        } else {
            f[3].to_string()
        };
        for p in matching {
            let mut raw = format!("allow from {} to {to} port {port}", f[5]);
            if f[1] != "any" {
                raw.push_str(&format!(" proto {}", f[1]));
            }
            rules.push(Rule {
                port: *p,
                from: (!anywhere).then(|| f[5].to_string()),
                raw,
            });
        }
    }
    rules
}

/// Picks the allow rules with our comment out of ufw's tuples, whatever their port.
fn parse_ufw_ours(text: &str) -> Vec<Rule> {
    let ours = comment_field();
    let mut rules = Vec::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if !f.contains(&ours.as_str()) {
            continue;
        }
        let (Some(proto), Some(port)) = (f.get(4), f.get(5).and_then(|p| p.parse().ok())) else {
            continue;
        };
        let proto = match *proto {
            "tcp" => "tcp",
            "udp" => "udp",
            _ => "any",
        };
        rules.extend(parse_ufw(line, &[Port { port, proto }]));
    }
    rules
}

/// firewalld's open ports and rich rules, as it lists them.
fn firewalld_lists() -> Result<(String, String)> {
    let query = |arg: &str| -> Result<String> {
        let out = Command::new("firewall-cmd")
            .args(["--permanent", arg])
            .output()
            .context("running firewall-cmd")?;
        if !out.status.success() {
            bail!(
                "firewall-cmd {arg}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    };
    Ok((query("--list-ports")?, query("--list-rich-rules")?))
}

/// firewalld keeps no comments, so a rule counts as ours when it is for one of the default
/// direct ports and reads exactly as Open writes it.
fn parse_firewalld_ours(rich: &str) -> Vec<Rule> {
    const DIRECT: [Port; 2] = [
        Port {
            port: crate::config::DEFAULT_RFB_PORT,
            proto: "tcp",
        },
        Port {
            port: 5353,
            proto: "udp",
        },
    ];
    let mut rules = parse_firewalld("", rich, &DIRECT);
    rules.retain(|r| {
        r.from
            .as_deref()
            .is_some_and(|net| r.raw == format!("--remove-rich-rule={}", rich_rule(net, r.port)))
    });
    rules
}

fn parse_firewalld(port_list: &str, rich: &str, ports: &[Port]) -> Vec<Rule> {
    let mut rules = Vec::new();
    for item in port_list.split_whitespace() {
        for p in ports.iter().filter(|p| item == p.to_string()) {
            rules.push(Rule {
                port: *p,
                from: None,
                raw: format!("--remove-port={item}"),
            });
        }
    }
    let attr = |line: &str, key: &str| -> Option<String> {
        let start = line.find(&format!("{key}=\""))? + key.len() + 2;
        let end = line[start..].find('"')? + start;
        Some(line[start..end].to_string())
    };
    for line in rich
        .lines()
        .map(str::trim)
        .filter(|l| l.ends_with("accept"))
    {
        let (Some(port), Some(proto)) = (attr(line, "port port"), attr(line, "protocol")) else {
            continue;
        };
        for p in ports
            .iter()
            .filter(|p| port == p.port.to_string() && proto == p.proto)
        {
            rules.push(Rule {
                port: *p,
                from: attr(line, "source address"),
                raw: format!("--remove-rich-rule={line}"),
            });
        }
    }
    rules
}

/// The networks this machine is on that a Mac could connect from: private IPv4, CGNAT (the
/// whole 100.64.0.0/10, as VPNs like Tailscale give single addresses) and unique-local IPv6.
/// Container and VM bridges are left out.
pub fn lan_networks() -> Vec<String> {
    let Ok(out) = Command::new("ip").args(["-j", "addr"]).output() else {
        return Vec::new();
    };
    parse_ip_addr(&String::from_utf8_lossy(&out.stdout))
}

fn parse_ip_addr(json: &str) -> Vec<String> {
    #[derive(serde::Deserialize)]
    struct Iface {
        ifname: String,
        #[serde(default)]
        addr_info: Vec<Addr>,
    }
    #[derive(serde::Deserialize)]
    struct Addr {
        local: Option<IpAddr>,
        prefixlen: Option<u8>,
    }
    let Ok(ifaces) = serde_json::from_str::<Vec<Iface>>(json) else {
        return Vec::new();
    };
    let mut nets = BTreeSet::new();
    for i in ifaces {
        if ["docker", "veth", "br-", "virbr", "vnet", "lo"]
            .iter()
            .any(|p| i.ifname.starts_with(p))
        {
            continue;
        }
        for a in i.addr_info {
            let (Some(ip), Some(len)) = (a.local, a.prefixlen) else {
                continue;
            };
            if let Some(n) = network(ip, len) {
                nets.insert(n);
            }
        }
    }
    nets.into_iter().collect()
}

fn network(ip: IpAddr, len: u8) -> Option<String> {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            if o[0] == 100 && (64..128).contains(&o[1]) {
                return Some("100.64.0.0/10".into());
            }
            if !v4.is_private() || !(8..=30).contains(&len) {
                return None;
            }
            let mask = u32::MAX << (32 - len);
            Some(format!("{}/{len}", Ipv4Addr::from(u32::from(v4) & mask)))
        }
        IpAddr::V6(v6) => {
            // Unique-local only (fc00::/7); global addresses would open the port to the internet.
            if v6.segments()[0] & 0xfe00 != 0xfc00 {
                return None;
            }
            let len = if len >= 128 { 48 } else { len };
            if len < 8 {
                return None;
            }
            let mask = u128::MAX << (128 - len);
            Some(format!("{}/{len}", Ipv6Addr::from(u128::from(v6) & mask)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const P5900: Port = Port {
        port: 5900,
        proto: "tcp",
    };
    const P5922: Port = Port {
        port: 5922,
        proto: "tcp",
    };
    const MDNS: Port = Port {
        port: 5353,
        proto: "udp",
    };

    #[test]
    fn ports_follow_the_settings() {
        let mut s = Settings {
            ssh_listen: "0.0.0.0:5922".parse().unwrap(),
            ..Default::default()
        };
        assert_eq!(ports(&s), [P5922]);
        s.rfb_listen = vec![
            "[::]:5900".parse().unwrap(),
            "127.0.0.1:5990".parse().unwrap(),
        ];
        s.bonjour = true;
        assert_eq!(ports(&s), [MDNS, P5900, P5922]);
        s.ssh_listen = "127.0.0.1:5922".parse().unwrap();
        s.bonjour = false;
        assert_eq!(ports(&s), [P5900]);
    }

    #[test]
    fn ufw_tuples() {
        let text = "\
### tuple ### allow tcp 5922 0.0.0.0/0 any 0.0.0.0/0 in
-A ufw-user-input -p tcp --dport 5922 -j ACCEPT
### tuple ### allow tcp 5900 0.0.0.0/0 any 192.168.50.0/24 in comment=656e6e796e2d766e63
### tuple ### allow udp 5353 0.0.0.0/0 any 192.168.50.0/24 in
### tuple ### allow tcp 5900 ::/0 any fc00:1040:1f:cac::/64 in
### tuple ### deny tcp 5900 0.0.0.0/0 any 10.0.0.0/8 in
### tuple ### allow tcp 22 0.0.0.0/0 any 0.0.0.0/0 in
";
        let rules = parse_ufw(text, &[P5900, P5922]);
        let shown: Vec<String> = rules.iter().map(Rule::to_string).collect();
        assert_eq!(
            shown,
            [
                "5922/tcp from anywhere",
                "5900/tcp from 192.168.50.0/24",
                "5900/tcp from fc00:1040:1f:cac::/64",
            ]
        );
        assert_eq!(
            rules[1].raw,
            "allow from 192.168.50.0/24 to any port 5900 proto tcp"
        );
    }

    #[test]
    fn firewalld_lists() {
        let rich = r#"rule family="ipv4" source address="192.168.50.0/24" port port="5900" protocol="tcp" accept
rule family="ipv4" source address="10.0.0.0/8" port port="22" protocol="tcp" accept"#;
        let rules = parse_firewalld("5922/tcp 80/tcp", rich, &[P5900, P5922]);
        let shown: Vec<String> = rules.iter().map(Rule::to_string).collect();
        assert_eq!(
            shown,
            ["5922/tcp from anywhere", "5900/tcp from 192.168.50.0/24"]
        );
        assert!(rules[1].raw.starts_with("--remove-rich-rule=rule family"));
    }

    #[test]
    fn commands_only_touch_what_is_needed() {
        let st = Status {
            manager: Some(Manager::Ufw),
            ports: vec![P5900, P5922],
            rules: parse_ufw(
                "### tuple ### allow tcp 5922 0.0.0.0/0 any 0.0.0.0/0 in\n",
                &[P5900, P5922],
            ),
            leftover: Vec::new(),
            known: true,
        };
        assert_eq!(st.closed(), [P5900]);
        let open = open_commands(&st, &["192.168.50.0/24".into()]).unwrap();
        assert_eq!(
            open,
            [argv(&[
                "ufw",
                "allow",
                "from",
                "192.168.50.0/24",
                "to",
                "any",
                "port",
                "5900",
                "proto",
                "tcp",
                "comment",
                COMMENT
            ])]
        );
        let close = close_commands(&st, &[]).unwrap();
        assert_eq!(
            close,
            [argv(&[
                "ufw",
                "delete",
                "allow",
                "from",
                "0.0.0.0/0",
                "to",
                "any",
                "port",
                "5922",
                "proto",
                "tcp"
            ])]
        );
        let fw = Status {
            manager: Some(Manager::Firewalld),
            ..st.clone()
        };
        let open = open_commands(&fw, &["fd00::/64".into()]).unwrap();
        assert_eq!(open.len(), 2);
        assert!(open[0][2].contains(r#"family="ipv6" source address="fd00::/64""#));
        assert_eq!(open[1], argv(&["firewall-cmd", "--reload"]));
        let none = Status {
            manager: None,
            ..st
        };
        assert!(open_commands(&none, &["10.0.0.0/8".into()]).is_err());
    }

    #[test]
    fn rules_only_root_can_read() {
        let st = Status {
            manager: Some(Manager::Ufw),
            ports: vec![P5900, P5922],
            rules: Vec::new(),
            leftover: Vec::new(),
            known: false,
        };
        // Open allows every port (ufw skips rules it already has); Close picks the rules as
        // root.
        assert_eq!(st.closed(), [P5900, P5922]);
        assert_eq!(open_commands(&st, &["10.0.0.0/8".into()]).unwrap().len(), 2);
        assert_eq!(
            close_commands(&st, &[MDNS]).unwrap(),
            [argv(&[
                "sh",
                "-c",
                &ufw_delete_script(&[P5900, P5922, MDNS], &UFW_FILES)
            ])]
        );
        assert!(st.summary().contains("only root"), "{}", st.summary());
    }

    const MIXED: &str = "\
*filter
### RULES ###

### tuple ### allow tcp 22 0.0.0.0/0 any 0.0.0.0/0 in
### tuple ### allow tcp 5900 0.0.0.0/0 any 192.168.1.0/24 in
### tuple ### allow any 5922 0.0.0.0/0 any 0.0.0.0/0 in comment=6d696e65
### tuple ### allow tcp 5999 0.0.0.0/0 any 10.0.0.0/8 in comment=656e6e796e2d766e63
### tuple ### allow udp 5353 0.0.0.0/0 any 10.0.0.0/8 in
### tuple ### deny tcp 5900 0.0.0.0/0 any 10.0.0.0/8 in
### tuple ### allow tcp 5900 ::/0 any fd00::/64 in comment=656e6e796e2d766e63
";

    #[test]
    fn root_deletes_the_rules_the_user_would_see() {
        let dir = std::env::temp_dir().join(format!("ennyn ufw {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("user.rules");
        std::fs::write(&file, MIXED).unwrap();
        let run = |ports: &[Port], ufw: &str| {
            let missing = dir.join("user6.rules");
            let files = [file.to_str().unwrap(), missing.to_str().unwrap()];
            let script = ufw_delete_script(ports, &files);
            Command::new("sh")
                .args(["-c", &format!("ufw() {{ {ufw}; }}\n{script}")])
                .output()
                .unwrap()
        };
        let both = run(&[P5900, P5922], "echo \"$@\"");
        let ours = run(&[], "echo \"$@\"");
        let failing = run(&[P5900], "return 1");
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(both.status.success());
        assert_eq!(
            String::from_utf8(both.stdout).unwrap(),
            "\
delete allow from 192.168.1.0/24 to any port 5900 proto tcp
delete allow from 0.0.0.0/0 to any port 5922
delete allow from 10.0.0.0/8 to any port 5999 proto tcp
delete allow from fd00::/64 to any port 5900 proto tcp
"
        );
        // With no ports, only the ones with our comment.
        assert_eq!(String::from_utf8(ours.stdout).unwrap().lines().count(), 2);
        assert!(!failing.status.success());
    }

    #[test]
    fn leftover_rules_are_shown_and_closed() {
        // Direct connections switched off: only SSH is needed, 5900 is still saved.
        let mut other = parse_ufw(MIXED, &[P5900]);
        other.extend(parse_ufw_ours(MIXED));
        let rules = parse_ufw(MIXED, &[P5922]);
        let st = Status {
            manager: Some(Manager::Ufw),
            ports: vec![P5922],
            leftover: leftover(&rules, other),
            rules,
            known: true,
        };
        assert_eq!(
            st.summary(),
            "ufw: open (5922/tcp); still open but not needed: 5900/tcp, 5999/tcp"
        );
        let close = close_commands(&st, &[P5900]).unwrap();
        let close: Vec<String> = close.iter().map(|c| c.join(" ")).collect();
        assert_eq!(
            close,
            [
                "ufw delete allow from 0.0.0.0/0 to any port 5922",
                "ufw delete allow from 192.168.1.0/24 to any port 5900 proto tcp",
                "ufw delete allow from fd00::/64 to any port 5900 proto tcp",
                "ufw delete allow from 10.0.0.0/8 to any port 5999 proto tcp",
            ]
        );
    }

    #[test]
    fn firewalld_rules_written_by_open_are_ours() {
        let other_app = r#"rule family="ipv4" source address="10.0.0.0/8" port port="5900" protocol="tcp" log accept"#;
        let rich = format!("{}\n{other_app}\n", rich_rule("192.168.1.0/24", P5900));
        let ours = parse_firewalld_ours(&rich);
        assert_eq!(ours.len(), 1);
        assert_eq!(ours[0].to_string(), "5900/tcp from 192.168.1.0/24");
    }

    #[test]
    fn networks_from_ip_addr() {
        let json = r#"[
 {"ifname":"lo","addr_info":[{"family":"inet","local":"127.0.0.1","prefixlen":8}]},
 {"ifname":"enp4s0","addr_info":[
   {"family":"inet","local":"192.168.50.11","prefixlen":24},
   {"family":"inet6","local":"fc00:1040:1f:cac:c988:cda2:23f0:1300","prefixlen":64},
   {"family":"inet6","local":"fe80::426a:98e8:8824:bfaf","prefixlen":64},
   {"family":"inet6","local":"2001:db8::5","prefixlen":64}]},
 {"ifname":"tailscale0","addr_info":[
   {"family":"inet","local":"100.101.102.103","prefixlen":32},
   {"family":"inet6","local":"fd7a:115c:a1e0::1","prefixlen":128}]},
 {"ifname":"docker0","addr_info":[{"family":"inet","local":"172.17.0.1","prefixlen":16}]},
 {"ifname":"wlan0","addr_info":[{"family":"inet","local":"203.0.113.9","prefixlen":24}]}
]"#;
        assert_eq!(
            parse_ip_addr(json),
            [
                "100.64.0.0/10",
                "192.168.50.0/24",
                "fc00:1040:1f:cac::/64",
                "fd7a:115c:a1e0::/48",
            ]
        );
    }

    #[test]
    fn quoting() {
        assert_eq!(shell_quote("5900"), "5900");
        assert_eq!(
            shell_quote(r#"--add-rich-rule=rule family="ipv4""#),
            r#"'--add-rich-rule=rule family="ipv4"'"#
        );
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
    }
}
