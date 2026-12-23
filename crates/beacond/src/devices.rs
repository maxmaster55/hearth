//! The devices Beacon knows: what it has seen join, what the person named
//! them, and how much each is using.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use hearth_proto::net::{Device, Medium};

use crate::db::Stored;
use crate::observe::Host;

/// How long a device may stay unseen before its record is written, so a
/// restart does not lose much. Its address or name changing writes at once.
const SAVE_EVERY_SECS: u64 = 300;

struct Known {
    stored: Stored,
    vendor: String,
    online: bool,
    medium: Medium,
    signal: Option<i32>,
    /// Counters as last observed, to turn totals into rates.
    down_total: u64,
    up_total: u64,
    /// The address they were counted for.
    counted_ip: String,
    /// False until the counters have been read once in this run.
    primed: bool,
    down: f64,
    up: f64,
    today: u64,
    saved_at: u64,
}

/// What one observation changed.
#[derive(Default)]
pub struct Update {
    /// Names of devices never seen before.
    pub joined: Vec<String>,
    /// Records to write to the database.
    pub save: Vec<Stored>,
}

pub struct Registry {
    known: BTreeMap<String, Known>,
    vendors: Vendors,
    /// The calendar day `today` counts for.
    day: u32,
}

/// Hardware-address prefixes and who they belong to, from the system's copy
/// of the IEEE registry when it has one.
#[derive(Default)]
pub struct Vendors(HashMap<[u8; 3], String>);

impl Vendors {
    pub fn load(extra: &Path) -> Vendors {
        let places = [
            extra,
            Path::new("/usr/share/hwdata/oui.txt"),
            Path::new("/usr/share/ieee-data/oui.txt"),
            Path::new("/var/lib/ieee-data/oui.txt"),
            Path::new("/usr/share/misc/oui.txt"),
        ];
        places
            .iter()
            .find_map(|path| std::fs::read_to_string(path).ok())
            .map(|text| Vendors::parse(&text))
            .unwrap_or_default()
    }

    /// Lines such as `28-6F-B9   (hex)\t\tNokia Shanghai Bell Co., Ltd.`.
    fn parse(text: &str) -> Vendors {
        let mut map = HashMap::new();
        for line in text.lines() {
            let Some((prefix, name)) = line.split_once("(hex)") else {
                continue;
            };
            let bytes: Vec<u8> = prefix
                .trim()
                .split('-')
                .filter_map(|part| u8::from_str_radix(part, 16).ok())
                .collect();
            if let [a, b, c] = bytes[..] {
                map.insert([a, b, c], name.trim().to_owned());
            }
        }
        Vendors(map)
    }

    /// Who made the device with this hardware address, or "".
    pub fn of(&self, mac: &str) -> String {
        let bytes: Vec<u8> = mac
            .split(':')
            .filter_map(|part| u8::from_str_radix(part, 16).ok())
            .collect();
        let [a, b, c, ..] = bytes[..] else {
            return String::new();
        };
        // Phones invent an address per network; the bit says so.
        if a & 0x02 != 0 {
            return "Private address".into();
        }
        self.0.get(&[a, b, c]).cloned().unwrap_or_default()
    }
}

/// A guess at what a device is, from what it calls itself and who made it.
fn kind(hostname: &str, vendor: &str) -> &'static str {
    let name = hostname.to_ascii_lowercase();
    let maker = vendor.to_ascii_lowercase();
    let named = |words: &[&str]| words.iter().any(|w| name.contains(w));
    let made = |words: &[&str]| words.iter().any(|w| maker.contains(w));
    if named(&[
        "phone", "pixel", "galaxy", "android", "ipad", "oneplus", "redmi",
    ]) {
        "phone"
    } else if named(&[
        "tv",
        "chromecast",
        "roku",
        "shield",
        "webos",
        "bravia",
        "firestick",
    ]) {
        "tv"
    } else if named(&["cam", "doorbell"]) || made(&["hikvision", "dahua", "reolink"]) {
        "camera"
    } else if named(&["print", "brn", "epson", "laserjet"]) || made(&["brother"]) {
        "printer"
    } else if named(&["switch", "playstation", "xbox", "ps4", "ps5", "steamdeck"])
        || made(&["nintendo"])
    {
        "console"
    } else if named(&["speaker", "echo", "homepod", "sonos", "nest"]) || made(&["sonos"]) {
        "speaker"
    } else if named(&["esp", "shelly", "tasmota", "sonoff", "tuya"]) || made(&["espressif", "tuya"])
    {
        "chip"
    } else if named(&["server", "nas", "pve", "proxmox", "truenas"]) {
        "server"
    } else if named(&["book", "thinkpad", "laptop", "desktop", "pc", "imac"]) {
        "laptop"
    } else {
        "device"
    }
}

impl Known {
    fn device(&self) -> Device {
        let stored = &self.stored;
        let named = !stored.name.is_empty();
        let name = if named {
            stored.name.clone()
        } else if !stored.hostname.is_empty() {
            stored.hostname.clone()
        } else if !self.vendor.is_empty() && self.vendor != "Private address" {
            format!("{} device", self.vendor)
        } else {
            "Unnamed device".into()
        };
        Device {
            mac: stored.mac.clone(),
            name,
            named,
            hostname: stored.hostname.clone(),
            vendor: self.vendor.clone(),
            kind: kind(
                &format!("{} {}", stored.name, stored.hostname),
                &self.vendor,
            )
            .into(),
            ip: stored.ip.clone(),
            online: self.online,
            medium: self.medium,
            signal_dbm: self.signal.filter(|_| self.online),
            down: self.down,
            up: self.up,
            today: self.today,
            first_seen: stored.first_seen,
            last_seen: stored.last_seen,
            is_new: !stored.seen,
        }
    }
}

impl Registry {
    pub fn new(stored: Vec<Stored>, vendors: Vendors) -> Registry {
        let known = stored
            .into_iter()
            .map(|stored| {
                let vendor = vendors.of(&stored.mac);
                let known = Known {
                    vendor,
                    online: false,
                    medium: Medium::Unknown,
                    signal: None,
                    down_total: 0,
                    up_total: 0,
                    counted_ip: String::new(),
                    primed: false,
                    down: 0.0,
                    up: 0.0,
                    today: 0,
                    saved_at: stored.last_seen,
                    stored,
                };
                (known.stored.mac.clone(), known)
            })
            .collect();
        Registry {
            known,
            vendors,
            day: 0,
        }
    }

    /// Takes in one observation made `dt` seconds after the last. While
    /// `settling`, devices that turn up are not announced as new: on first
    /// start everything is new, and that is not news.
    pub fn update(
        &mut self,
        hosts: &[Host],
        now: u64,
        dt: f64,
        day: u32,
        settling: bool,
    ) -> Update {
        let mut update = Update::default();
        if day != self.day {
            self.day = day;
            for known in self.known.values_mut() {
                known.today = 0;
            }
        }
        for known in self.known.values_mut() {
            known.online = false;
            known.down = 0.0;
            known.up = 0.0;
        }
        for host in hosts {
            let fresh = !self.known.contains_key(&host.mac);
            // A lease outlives a visit. Someone who has not been here since
            // Beacon looks, or who was just forgotten, has not joined.
            if fresh && !host.online && !settling {
                continue;
            }
            let known = self.known.entry(host.mac.clone()).or_insert_with(|| Known {
                stored: Stored {
                    mac: host.mac.clone(),
                    first_seen: now,
                    seen: settling,
                    ..Stored::default()
                },
                vendor: String::new(),
                online: false,
                medium: Medium::Unknown,
                signal: None,
                // Start from the current totals, so history before we looked
                // does not arrive as one burst.
                down_total: host.down_total,
                up_total: host.up_total,
                counted_ip: host.ip.clone(),
                primed: true,
                down: 0.0,
                up: 0.0,
                today: 0,
                saved_at: 0,
            });
            if known.vendor.is_empty() {
                known.vendor = if host.vendor.is_empty() {
                    self.vendors.of(&host.mac)
                } else {
                    host.vendor.clone()
                };
            }
            let mut changed = fresh;
            if !host.hostname.is_empty() && host.hostname != known.stored.hostname {
                known.stored.hostname = host.hostname.clone();
                changed = true;
            }
            if !host.ip.is_empty() && host.ip != known.stored.ip {
                known.stored.ip = host.ip.clone();
                changed = true;
            }
            if host.medium != Medium::Unknown {
                known.medium = host.medium;
            }
            known.signal = host.signal;
            known.online = host.online;
            // Another address has another counter: what it had reached, maybe
            // for a device that had the address before, is not news.
            if known.counted_ip != host.ip {
                known.counted_ip = host.ip.clone();
                known.primed = false;
            }
            // A counter that went backwards was reset with the rules.
            let delta = |new: u64, old: u64| match (known.primed, new >= old) {
                // The first reading only sets the starting point.
                (false, _) => 0,
                (true, true) => new - old,
                (true, false) => new,
            };
            let (down, up) = (
                delta(host.down_total, known.down_total),
                delta(host.up_total, known.up_total),
            );
            known.down_total = host.down_total;
            known.up_total = host.up_total;
            known.primed = true;
            if dt > 0.0 {
                known.down = down as f64 / dt;
                known.up = up as f64 / dt;
            }
            known.today += down + up;
            if host.online {
                known.stored.last_seen = now;
            }
            if changed || now.saturating_sub(known.saved_at) >= SAVE_EVERY_SECS && host.online {
                known.saved_at = now;
                update.save.push(known.stored.clone());
            }
            if fresh && !settling {
                update.joined.push(known.device().name);
            }
        }
        update
    }

    /// Everything known: online first, then by name.
    pub fn list(&self) -> Vec<Device> {
        let mut devices: Vec<Device> = self.known.values().map(Known::device).collect();
        devices.sort_by(|a, b| {
            b.online
                .cmp(&a.online)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.mac.cmp(&b.mac))
        });
        devices
    }

    /// The device's name, or its hardware address if it is not known.
    pub fn name_of(&self, mac: &str) -> String {
        self.known
            .get(mac)
            .map_or_else(|| mac.to_owned(), |known| known.device().name)
    }

    pub fn ip_of(&self, mac: &str) -> Option<String> {
        self.known
            .get(mac)
            .map(|known| known.stored.ip.clone())
            .filter(|ip| !ip.is_empty())
    }

    /// Changes what is remembered about a device. `None` if it is not known.
    pub fn edit(&mut self, mac: &str, f: impl FnOnce(&mut Stored)) -> Option<Stored> {
        let known = self.known.get_mut(mac)?;
        f(&mut known.stored);
        Some(known.stored.clone())
    }

    /// Forgets a device that is away. False if it is online or unknown.
    pub fn forget(&mut self, mac: &str) -> bool {
        match self.known.get(mac) {
            Some(known) if !known.online => {
                self.known.remove(mac);
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(mac: &str, name: &str, down_total: u64) -> Host {
        Host {
            mac: mac.into(),
            ip: "192.168.1.42".into(),
            hostname: name.into(),
            online: true,
            medium: Medium::Wifi5,
            down_total,
            ..Host::default()
        }
    }

    const TV: &str = "a8:23:fe:91:0c:5e";

    #[test]
    fn vendors_come_from_the_registry_file() {
        let vendors = Vendors::parse(
            "OUI/MA-L\t\tOrganization\n\nA8-23-FE   (hex)\t\tLG Electronics\nA823FE     (base 16)\t\tLG Electronics\n",
        );
        assert_eq!(vendors.of(TV), "LG Electronics");
        assert_eq!(vendors.of("00:11:22:33:44:55"), "");
        // The second-lowest bit of the first byte marks an invented address.
        assert_eq!(vendors.of("da:a1:19:00:00:01"), "Private address");
    }

    #[test]
    fn first_start_is_quiet_then_new_devices_are_announced() {
        let mut registry = Registry::new(Vec::new(), Vendors::default());
        let update = registry.update(&[host(TV, "lgwebostv", 0)], 100, 2.0, 1, true);
        assert!(update.joined.is_empty());
        assert_eq!(update.save.len(), 1);
        assert!(!registry.list()[0].is_new);

        let update = registry.update(
            &[
                host(TV, "lgwebostv", 0),
                host("24:6f:28:3f:a2:c8", "espressif-3fa2", 0),
            ],
            200,
            2.0,
            1,
            false,
        );
        assert_eq!(update.joined, ["espressif-3fa2"]);
        let devices = registry.list();
        let fresh = devices
            .iter()
            .find(|d| d.hostname == "espressif-3fa2")
            .unwrap();
        assert!(fresh.is_new && fresh.kind == "chip" && fresh.first_seen == 200);
    }

    #[test]
    fn totals_become_rates_and_a_daily_sum() {
        let mut registry = Registry::new(Vec::new(), Vendors::default());
        registry.update(&[host(TV, "tv", 1_000_000)], 100, 2.0, 1, true);
        // What was counted before the first look is not today's use.
        assert_eq!(registry.list()[0].today, 0);
        registry.update(&[host(TV, "tv", 3_000_000)], 102, 2.0, 1, true);
        let device = &registry.list()[0];
        assert_eq!(device.down, 1_000_000.0);
        assert_eq!(device.today, 2_000_000);
        // The rules were reloaded and the counter began again.
        registry.update(&[host(TV, "tv", 500)], 104, 2.0, 1, true);
        assert_eq!(registry.list()[0].today, 2_000_500);
        // A new day starts the sum again.
        registry.update(&[host(TV, "tv", 500)], 106, 2.0, 2, true);
        assert_eq!(registry.list()[0].today, 0);
    }

    #[test]
    fn a_new_address_does_not_bring_its_old_traffic() {
        let mut registry = Registry::new(Vec::new(), Vendors::default());
        registry.update(&[host(TV, "tv", 1_000)], 100, 2.0, 1, true);
        let mut moved = host(TV, "tv", 5_000_000);
        moved.ip = "192.168.1.60".into();
        registry.update(&[moved.clone()], 102, 2.0, 1, true);
        assert_eq!(registry.list()[0].today, 0);
        moved.down_total += 700;
        registry.update(&[moved], 104, 2.0, 1, true);
        assert_eq!(registry.list()[0].today, 700);
    }

    #[test]
    fn a_forgotten_device_does_not_join_again_from_its_lease() {
        let mut registry = Registry::new(Vec::new(), Vendors::default());
        registry.update(&[host(TV, "tv", 0)], 100, 2.0, 1, true);
        let mut away = host(TV, "tv", 0);
        away.online = false;
        registry.update(&[away.clone()], 200, 2.0, 1, false);
        assert!(registry.forget(TV));
        let update = registry.update(&[away], 202, 2.0, 1, false);
        assert!(update.joined.is_empty() && registry.list().is_empty());
        let update = registry.update(&[host(TV, "tv", 0)], 300, 2.0, 1, false);
        assert_eq!(update.joined, ["tv"]);
    }

    #[test]
    fn a_device_that_is_not_observed_is_away_and_keeps_its_name() {
        let mut registry = Registry::new(Vec::new(), Vendors::default());
        registry.update(&[host(TV, "lgwebostv", 0)], 100, 2.0, 1, true);
        registry
            .edit(TV, |stored| stored.name = "Living-room TV".into())
            .unwrap();
        assert!(!registry.forget(TV), "an online device is not forgotten");
        registry.update(&[], 200, 2.0, 1, true);
        let device = &registry.list()[0];
        assert!(!device.online && device.named && device.name == "Living-room TV");
        assert_eq!(device.last_seen, 100);
        assert_eq!(device.kind, "tv");
        assert!(registry.forget(TV));
        assert!(registry.list().is_empty());
    }

    #[test]
    fn a_device_known_from_before_does_not_start_with_a_burst() {
        let stored = Stored {
            mac: TV.into(),
            ..Stored::default()
        };
        let mut registry = Registry::new(vec![stored], Vendors::default());
        // The counters have been running since long before this start.
        registry.update(&[host(TV, "tv", 9_000_000_000)], 100, 2.0, 1, false);
        let device = &registry.list()[0];
        assert_eq!((device.today, device.down), (0, 0.0));
        registry.update(&[host(TV, "tv", 9_000_002_000)], 102, 2.0, 1, false);
        assert_eq!(registry.list()[0].today, 2_000);
    }

    #[test]
    fn names_fall_back_sensibly() {
        let stored = Stored {
            mac: "00:1b:a9:44:07:30".into(),
            ..Stored::default()
        };
        let vendors = Vendors::parse("00-1B-A9   (hex)\t\tBrother Industries\n");
        let registry = Registry::new(vec![stored], vendors);
        let device = &registry.list()[0];
        assert_eq!(device.name, "Brother Industries device");
        assert_eq!(device.kind, "printer");
        assert_eq!(registry.name_of("unknown"), "unknown");
    }
}
