//! The way out through a remote server: sing-box's settings, the links such
//! servers hand out, whether the server answers, and the routing that sends
//! marked traffic into the tunnel.
//!
//! The firewall marks what should go there (see `render`). A rule of ours
//! gives marked traffic a routing table with one way out, sing-box's port.
//! If that port goes away, the kernel falls back to the usual way out, and
//! there the firewall refuses marked traffic.

use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use hearth_kit::host::{find, output, write};
use hearth_proto::net::{Config, Fallback, Tunnel, TunnelKind, TunnelState, TUNNEL_IFACE};
use serde_json::{json, Value};
use tokio::net::UdpSocket;
use tokio::process::Command;

/// Carried by packets on their way to the remote server.
pub const MARK: &str = "0xbea";
const TABLE: &str = "3050";
/// Our two routing rules. The first lets more exact routes than the default
/// one win: the home network, Docker's, the person's own.
const NEAR_RULE: &str = "3050";
const FAR_RULE: &str = "3051";
/// Where sing-box answers lookups made through the server, on loopback.
pub const DNS_PORT: u16 = 5383;
const TEST_PORT: u16 = 5384;
/// sing-box's end of the tunnel, out of a range nobody routes.
const ADDRESS: &str = "198.18.254.1/30";
/// Lookups without an answer, in a row, that make the server gone.
const GONE_AFTER: u32 = 3;
const ANSWER_WITHIN: Duration = Duration::from_secs(4);
/// How long a test may take to get through.
const TEST_FOR: Duration = Duration::from_secs(10);

// ---- sing-box ---------------------------------------------------------------

fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => !(ip.is_private() || ip.is_loopback() || ip.is_link_local()),
        IpAddr::V6(ip) => !(ip.is_loopback() || (ip.segments()[0] & 0xfe00) == 0xfc00),
    }
}

/// The first DNS server that can also be asked from elsewhere: not one on
/// the home network.
pub fn far_dns(config: &Config) -> Option<&str> {
    let public = |text: &&String| text.parse().is_ok_and(is_public);
    config.dns.upstream.iter().find(public).map(String::as_str)
}

/// Whether the home's lookups go through the server.
pub fn carries_dns(config: &Config) -> bool {
    config.tunnel.enabled && config.tunnel.dns && far_dns(config).is_some()
}

fn server_name(tunnel: &Tunnel) -> &str {
    if tunnel.sni.is_empty() {
        &tunnel.host
    } else {
        &tunnel.sni
    }
}

/// The server, as a sing-box outbound.
fn outbound(tunnel: &Tunnel) -> Value {
    let mut out = json!({
        "tag": "server",
        "server": tunnel.host,
        "server_port": tunnel.port,
    });
    let tls = json!({ "enabled": true, "server_name": server_name(tunnel) });
    match tunnel.kind {
        TunnelKind::Reality => {
            out["type"] = "vless".into();
            out["uuid"] = tunnel.id.as_str().into();
            if tunnel.vision {
                out["flow"] = "xtls-rprx-vision".into();
            }
            out["tls"] = tls;
            // REALITY only works with a browser's way of saying hello.
            out["tls"]["utls"] = json!({ "enabled": true, "fingerprint": "chrome" });
            out["tls"]["reality"] = json!({
                "enabled": true,
                "public_key": tunnel.public_key,
                "short_id": tunnel.short_id,
            });
        }
        TunnelKind::Websocket => {
            out["type"] = "vless".into();
            out["uuid"] = tunnel.id.as_str().into();
            out["tls"] = tls;
            let host = if tunnel.host_header.is_empty() {
                server_name(tunnel)
            } else {
                &tunnel.host_header
            };
            out["transport"] = json!({
                "type": "ws",
                "path": tunnel.path,
                "headers": { "Host": host },
            });
        }
        TunnelKind::Trojan => {
            out["type"] = "trojan".into();
            out["password"] = tunnel.password.as_str().into();
            out["tls"] = tls;
        }
        TunnelKind::Ssh => {
            out["type"] = "ssh".into();
            out["user"] = tunnel.user.as_str().into();
            out["host_key"] = json!([tunnel.host_key]);
            if tunnel.private_key.is_empty() {
                out["password"] = tunnel.password.as_str().into();
            } else {
                out["private_key"] = tunnel.private_key.as_str().into();
            }
        }
    }
    out
}

fn sing_box(config: &Config, dns_port: u16, with_port: bool) -> String {
    let tunnel = &config.tunnel;
    let ssh = tunnel.kind == TunnelKind::Ssh;
    let near = &config.dns.upstream[0];
    let mut inbounds = vec![json!({
        "type": "direct",
        "tag": "names",
        "listen": "127.0.0.1",
        "listen_port": dns_port,
    })];
    if with_port {
        inbounds.push(json!({
            "type": "tun",
            "tag": "home",
            "interface_name": TUNNEL_IFACE,
            "address": [ADDRESS],
            "mtu": 1500,
            // Beacon does the routing.
            "auto_route": false,
            // In sing-box itself: the others need holes in the firewall.
            "stack": "gvisor",
        }));
    }
    let mut rules = vec![json!({ "inbound": "names", "action": "hijack-dns" })];
    if ssh {
        // SSH carries no UDP. Lookups are the one use of it that can be
        // turned into TCP here.
        rules.push(json!({ "port": 53, "action": "hijack-dns" }));
    }
    let settings = json!({
        "log": { "level": "warn" },
        "dns": {
            "servers": [
                {
                    "type": if ssh { "tcp" } else { "udp" },
                    "tag": "far",
                    "server": far_dns(config).unwrap_or("9.9.9.9"),
                    "detour": "server",
                },
                // Only for finding the server itself.
                { "type": "udp", "tag": "near", "server": near },
            ],
            "final": "far",
            // dnsmasq remembers; here an answer must prove the server works.
            "disable_cache": true,
        },
        "inbounds": inbounds,
        "outbounds": [outbound(tunnel)],
        "route": {
            "rules": rules,
            "final": "server",
            "default_domain_resolver": "near",
        },
    });
    serde_json::to_string_pretty(&settings).expect("JSON serialises") + "\n"
}

/// sing-box's settings file.
pub fn settings(config: &Config) -> String {
    sing_box(config, DNS_PORT, true)
}

/// `config` with nothing secret about the server in it.
pub fn without_secrets(config: &Config) -> Config {
    let mut config = config.clone();
    let tunnel = &mut config.tunnel;
    for secret in [
        &mut tunnel.id,
        &mut tunnel.password,
        &mut tunnel.private_key,
        &mut tunnel.short_id,
    ] {
        if !secret.is_empty() {
            *secret = "(hidden)".into();
        }
    }
    config
}

// ---- Links ------------------------------------------------------------------

/// Undoes `%20` and the like.
fn unescape(text: &str) -> Result<String, String> {
    let bad = || "That link is damaged: copy all of it again.".to_owned();
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.bytes();
    while let Some(byte) = rest.next() {
        if byte != b'%' {
            bytes.push(byte);
            continue;
        }
        let mut digit = || rest.next().and_then(|b| (b as char).to_digit(16));
        let (high, low) = (digit().ok_or_else(bad)?, digit().ok_or_else(bad)?);
        bytes.push((high * 16 + low) as u8);
    }
    String::from_utf8(bytes).map_err(|_| bad())
}

/// Fills `tunnel` in from a `vless://`, `trojan://` or `ssh://` link. Who
/// uses the server, and what happens without it, stays as it is.
pub fn read_link(tunnel: &Tunnel, link: &str) -> Result<Tunnel, String> {
    const KINDS: &str = "Paste a link that starts with vless://, trojan:// or ssh://.";
    let (scheme, rest) = link.trim().split_once("://").ok_or(KINDS)?;
    if !matches!(scheme, "vless" | "trojan" | "ssh") {
        return Err(KINDS.into());
    }
    let (rest, name) = rest.split_once('#').unwrap_or((rest, ""));
    let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (login, place) = rest
        .rsplit_once('@')
        .ok_or("That link has no login in it. Copy all of it again.")?;
    let place = place.trim_end_matches('/');
    let (host, port) = match place.rsplit_once(':') {
        // An IPv6 address without a port ends in "]".
        Some((host, port)) if !port.ends_with(']') => (
            host,
            port.parse()
                .map_err(|_| "The port in that link is not a number.")?,
        ),
        _ if scheme == "ssh" => (place, 22),
        _ => (place, 443),
    };
    let mut asked = std::collections::HashMap::new();
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        asked.insert(key, unescape(value)?);
    }
    let mut take = |key: &str| asked.remove(key).unwrap_or_default();
    let mut new = Tunnel {
        name: unescape(name)?.trim().to_owned(),
        host: host.trim_matches(['[', ']']).to_owned(),
        port,
        enabled: tunnel.enabled,
        who: tunnel.who,
        guests: tunnel.guests,
        fallback: tunnel.fallback,
        dns: tunnel.dns,
        ..Tunnel::default()
    };
    let (transport, security) = (take("type"), take("security"));
    let plain = matches!(transport.as_str(), "" | "tcp" | "raw");
    match scheme {
        "vless" => {
            new.id = unescape(login)?;
            new.sni = take("sni");
            match (security.as_str(), transport.as_str()) {
                ("reality", _) if plain => {
                    new.kind = TunnelKind::Reality;
                    new.public_key = take("pbk");
                    new.short_id = take("sid");
                    new.vision = !take("flow").is_empty();
                }
                ("tls", "ws") => {
                    new.kind = TunnelKind::Websocket;
                    new.host_header = take("host");
                    let path = take("path");
                    if !path.is_empty() {
                        new.path = path;
                    }
                }
                ("" | "none", _) => {
                    return Err("That server uses no encryption, so everyone on the way could read along. Beacon does not use such a server.".into())
                }
                _ => {
                    return Err("Beacon can use VLESS with REALITY, or with a WebSocket and TLS. That link is for another kind.".into())
                }
            }
        }
        "trojan" => {
            if !plain {
                return Err(
                    "Beacon can use Trojan over plain TLS. That link is for another kind.".into(),
                );
            }
            new.kind = TunnelKind::Trojan;
            new.password = unescape(login)?;
            new.sni = take("sni");
        }
        "ssh" => {
            new.kind = TunnelKind::Ssh;
            let (user, password) = login.split_once(':').unwrap_or((login, ""));
            new.user = unescape(user)?;
            new.password = unescape(password)?;
        }
        _ => return Err(KINDS.into()),
    }
    // A link seldom has everything. What is there is worth keeping.
    if new.missing().is_some() {
        new.enabled = false;
    }
    Ok(new)
}

// ---- Whether it answers -----------------------------------------------------

/// How the server has been answering.
#[derive(Default)]
pub struct Health {
    pub latency_ms: Option<f32>,
    answered: bool,
    lost_in_a_row: u32,
    /// The settings this is about.
    about: Tunnel,
}

impl Health {
    pub fn note(&mut self, tunnel: &Tunnel, reply: Option<f32>) {
        if self.about != *tunnel {
            *self = Health {
                about: tunnel.clone(),
                ..Health::default()
            };
        }
        self.latency_ms = reply;
        if reply.is_some() {
            self.answered = true;
            self.lost_in_a_row = 0;
        } else {
            self.lost_in_a_row += 1;
        }
    }

    pub fn state(&self, tunnel: &Tunnel) -> TunnelState {
        if !tunnel.enabled {
            TunnelState::Off
        } else if self.about != *tunnel {
            TunnelState::Connecting
        } else if self.lost_in_a_row >= GONE_AFTER {
            TunnelState::Down
        } else if self.answered {
            TunnelState::Up
        } else {
            TunnelState::Connecting
        }
    }

    /// Whether traffic should go out the normal way for now.
    pub fn bypass(&self, tunnel: &Tunnel) -> bool {
        tunnel.fallback == Fallback::Direct && self.state(tunnel) == TunnelState::Down
    }
}

/// Asks for the root's name servers, which every DNS server knows, and
/// times the answer in milliseconds.
async fn ask(port: u16) -> Option<f32> {
    const QUESTION: [u8; 17] = [0xbe, 0xac, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 1];
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.ok()?;
    let asked = Instant::now();
    socket
        .send_to(&QUESTION, (Ipv4Addr::LOCALHOST, port))
        .await
        .ok()?;
    let mut answer = [0; 1500];
    let (size, _) = tokio::time::timeout(ANSWER_WITHIN, socket.recv_from(&mut answer))
        .await
        .ok()?
        .ok()?;
    // Any answer from afar will do, also a refusal. "I could not find out"
    // (2) is sing-box's own, when it did not get through.
    let good = size >= 12 && answer[..2] == QUESTION[..2] && answer[3] & 0x0f != 2;
    good.then(|| asked.elapsed().as_secs_f32() * 1000.0)
}

/// One lookup through the running tunnel.
pub async fn probe() -> Option<f32> {
    ask(DNS_PORT).await
}

/// Tries the server in `config` beside whatever is running. Returns how
/// long a lookup took, or why there was none.
pub async fn test(config: &Config, run: &Path) -> Result<f32, String> {
    let program = find("sing-box").ok_or(
        "sing-box is not installed on this machine, and Beacon needs it to reach the server.",
    )?;
    let file = run.join("tunnel-test.json");
    write(&file, &sing_box(config, TEST_PORT, false), true)?;
    let mut child = Command::new(program)
        .args(["--disable-color", "run", "-c"])
        .arg(&file)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("cannot start sing-box: {e}"))?;
    let until = Instant::now() + TEST_FOR;
    let mut took = None;
    while took.is_none() && Instant::now() < until && matches!(child.try_wait(), Ok(None)) {
        tokio::time::sleep(Duration::from_millis(300)).await;
        took = ask(TEST_PORT).await;
    }
    if took.is_some() {
        // The first one also paid for connecting.
        took = ask(TEST_PORT).await.or(took);
    }
    let _ = child.start_kill();
    let said = child
        .wait_with_output()
        .await
        .map(|out| String::from_utf8_lossy(&out.stderr).into_owned())
        .unwrap_or_default();
    let _ = std::fs::remove_file(&file);
    took.ok_or_else(|| {
        let title = config.tunnel.title();
        let why = said
            .lines()
            .rev()
            .find(|line| line.contains("ERROR") || line.contains("FATAL"))
            .map(|line| format!(" sing-box says: {}", line.trim()))
            .unwrap_or_default();
        format!("{title} did not answer.{why}")
    })
}

// ---- Routing ----------------------------------------------------------------

/// Whether both of our rules are in what `ip rule` lists.
fn has_rules(listed: &str) -> bool {
    [NEAR_RULE, FAR_RULE].iter().all(|pref| {
        listed
            .lines()
            .any(|line| line.starts_with(&format!("{pref}:")))
    })
}

/// Sends marked traffic to the tunnel, or, with `on` false, stops that.
/// Safe to repeat: networkd takes rules it does not know away when it
/// restarts, and sing-box's port is a new one after each start of its own.
pub async fn steer(on: bool, new_port: bool) -> Result<(), String> {
    let listed = output("ip", &["-4", "rule"]).await?;
    if !on || !has_rules(&listed) {
        for pref in [NEAR_RULE, FAR_RULE] {
            while output("ip", &["-4", "rule", "del", "pref", pref])
                .await
                .is_ok()
            {}
        }
    }
    if !on {
        // Fails when there is none, which is what is wanted.
        let _ = output("ip", &["-4", "route", "flush", "table", TABLE]).await;
        return Ok(());
    }
    if new_port {
        // Answers come in here from addresses the usual routes say are
        // elsewhere. Loose checking (2) allows that.
        let filter = format!("/proc/sys/net/ipv4/conf/{TUNNEL_IFACE}/rp_filter");
        let _ = std::fs::write(filter, "2");
        let route = [
            "-4",
            "route",
            "replace",
            "default",
            "dev",
            TUNNEL_IFACE,
            "table",
            TABLE,
        ];
        output("ip", &route).await?;
    }
    if !has_rules(&listed) {
        let near = [
            "-4",
            "rule",
            "add",
            "pref",
            NEAR_RULE,
            "fwmark",
            MARK,
            "lookup",
            "main",
            "suppress_prefixlength",
            "0",
        ];
        let far = [
            "-4", "rule", "add", "pref", FAR_RULE, "fwmark", MARK, "lookup", TABLE,
        ];
        output("ip", &near).await?;
        output("ip", &far).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hearth_proto::net::TunnelUse;

    const ID: &str = "b831381d-6324-4d53-ad4f-8cda48b30811";
    const PUBLIC: &str = "jNXHt1yRo0vDuchQlIP6Z0ZvjT3KtzVI-T4E7RoLJS0";

    fn config(tunnel: Tunnel) -> Config {
        Config {
            tunnel,
            ..Config::default()
        }
    }

    #[test]
    fn a_reality_link_fills_everything_in() {
        let before = Tunnel {
            enabled: true,
            who: TunnelUse::Chosen,
            fallback: Fallback::Direct,
            ..Tunnel::default()
        };
        let link = format!("vless://{ID}@203.0.113.24:8443?type=tcp&security=reality&pbk={PUBLIC}&sid=0123abcd&sni=www.example.com&fp=chrome&flow=xtls-rprx-vision#My%20Dubai");
        let tunnel = read_link(&before, &link).unwrap();
        assert_eq!(tunnel.name, "My Dubai");
        assert_eq!((tunnel.host.as_str(), tunnel.port), ("203.0.113.24", 8443));
        assert_eq!(tunnel.missing(), None);
        assert!(tunnel.enabled && tunnel.vision);
        assert_eq!(tunnel.who, TunnelUse::Chosen);
        assert_eq!(tunnel.fallback, Fallback::Direct);
        let out: Value = serde_json::from_str(&settings(&config(tunnel))).unwrap();
        let server = &out["outbounds"][0];
        assert_eq!(server["type"], "vless");
        assert_eq!(server["flow"], "xtls-rprx-vision");
        assert_eq!(server["tls"]["server_name"], "www.example.com");
        assert_eq!(server["tls"]["reality"]["public_key"], PUBLIC);
        assert_eq!(server["tls"]["reality"]["short_id"], "0123abcd");
    }

    #[test]
    fn websocket_trojan_and_ssh_links() {
        let read = |link: &str| read_link(&Tunnel::default(), link).unwrap();
        let ws = read(&format!("vless://{ID}@vpn.example.org:443?type=ws&security=tls&path=%2Ftunnel&host=cdn.example.org#ws"));
        assert_eq!(
            (ws.kind, ws.path.as_str()),
            (TunnelKind::Websocket, "/tunnel")
        );
        let out = outbound(&ws);
        // Without a name of its own, the server's own is shown and checked.
        assert_eq!(out["tls"]["server_name"], "vpn.example.org");
        assert_eq!(out["transport"]["headers"]["Host"], "cdn.example.org");

        let trojan = read("trojan://p%40ss@[2001:db8::7]:443?sni=vpn.example.org");
        assert_eq!(
            (trojan.host.as_str(), trojan.password.as_str()),
            ("2001:db8::7", "p@ss")
        );
        assert_eq!(trojan.missing(), None);

        // The key that proves which server it is does not come with a link.
        let ssh = read("ssh://beacon:secret@203.0.113.24");
        assert_eq!(
            (ssh.kind, ssh.port, ssh.user.as_str()),
            (TunnelKind::Ssh, 22, "beacon")
        );
        assert_eq!(ssh.missing(), Some("the server's host key"));
    }

    #[test]
    fn links_that_cannot_work_say_why() {
        let read = |link: &str| read_link(&Tunnel::default(), link).unwrap_err();
        assert!(read("https://example.com").contains("vless://"));
        assert!(read("trojan://example.com").contains("login"));
        assert!(read("hello").contains("vless://"));
        assert!(read("vmess://a@b:1").contains("vless://"));
        assert!(
            read(&format!("vless://{ID}@a.example:80?type=ws&security=none"))
                .contains("no encryption")
        );
        assert!(read(&format!(
            "vless://{ID}@a.example:443?type=grpc&security=tls"
        ))
        .contains("another kind"));
        assert!(read(&format!("vless://{ID}@a.example:4x?security=tls")).contains("port"));
        assert!(read("trojan://a%4@b:1").contains("damaged"));
    }

    #[test]
    fn ssh_looks_names_up_over_tcp() {
        let tunnel = Tunnel {
            kind: TunnelKind::Ssh,
            ..Tunnel::default()
        };
        let out: Value = serde_json::from_str(&settings(&config(tunnel))).unwrap();
        assert_eq!(out["dns"]["servers"][0]["type"], "tcp");
        assert_eq!(out["route"]["rules"][1]["port"], 53);
    }

    #[test]
    fn a_dns_server_at_home_is_not_asked_from_afar() {
        let mut config = config(Tunnel {
            enabled: true,
            ..Tunnel::default()
        });
        config.dns.upstream = vec!["192.168.1.5".into()];
        assert!(!carries_dns(&config));
        config.dns.upstream.push("9.9.9.9".into());
        assert_eq!(far_dns(&config), Some("9.9.9.9"));
        assert!(carries_dns(&config));
        config.tunnel.dns = false;
        assert!(!carries_dns(&config));
    }

    #[test]
    fn it_takes_a_few_lost_lookups_to_be_down_and_one_answer_to_be_back() {
        let mut tunnel = Tunnel {
            enabled: true,
            ..Tunnel::default()
        };
        let mut health = Health::default();
        assert_eq!(health.state(&Tunnel::default()), TunnelState::Off);
        assert_eq!(health.state(&tunnel), TunnelState::Connecting);
        health.note(&tunnel, Some(150.0));
        assert_eq!(health.state(&tunnel), TunnelState::Up);
        health.note(&tunnel, None);
        health.note(&tunnel, None);
        assert_eq!(health.state(&tunnel), TunnelState::Up);
        health.note(&tunnel, None);
        assert_eq!(health.state(&tunnel), TunnelState::Down);
        assert!(!health.bypass(&tunnel));
        health.note(&tunnel, Some(150.0));
        assert_eq!(health.state(&tunnel), TunnelState::Up);
        // Other settings: nothing is known about them yet.
        tunnel.fallback = Fallback::Direct;
        assert_eq!(health.state(&tunnel), TunnelState::Connecting);
        for _ in 0..3 {
            health.note(&tunnel, None);
        }
        assert!(health.bypass(&tunnel));
    }

    #[test]
    fn our_rules_are_recognised() {
        let both = "0:\tfrom all lookup local\n3050:\tfrom all fwmark 0xbea lookup main suppress_prefixlength 0\n3051:\tfrom all fwmark 0xbea lookup 3050\n32766:\tfrom all lookup main\n";
        assert!(has_rules(both));
        assert!(!has_rules(
            "0:\tfrom all lookup local\n3051:\tfrom all fwmark 0xbea lookup 3050\n"
        ));
    }
}
