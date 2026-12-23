//! Samples the machine itself: CPU, memory, disks, network and temperature.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use hearth_proto::Disk;

use crate::db::{Sample, Store};
use crate::{now, smart};
use sysinfo::{Components, DiskKind, Disks, Networks, System};

use crate::Shared;

const INTERVAL: Duration = Duration::from_secs(1);
/// One history sample per this many live samples.
const HISTORY_EVERY: u64 = 10;

/// Filesystems that are not storage a person would recognise.
const PSEUDO_FS: &[&str] = &[
    "tmpfs", "devtmpfs", "overlay", "squashfs", "ramfs", "efivarfs", "proc", "sysfs", "nsfs",
];

pub async fn sample_loop(shared: Arc<Shared>) {
    let mut sys = System::new();
    let mut disks = Disks::new_with_refreshed_list();
    let mut networks = Networks::new_with_refreshed_list();
    let mut components = Components::new_with_refreshed_list();
    let host = System::host_name().unwrap_or_else(|| "server".into());
    // CPU use is a difference between two readings, so take the first now.
    sys.refresh_cpu_usage();
    let mut last = Instant::now();
    let mut tick = 0u64;

    // A short first wait, so a browser that connects right after start
    // still gets real numbers almost at once.
    let mut wait = Duration::from_millis(250);

    loop {
        tokio::time::sleep(wait).await;
        wait = INTERVAL;
        sys.refresh_cpu_usage();
        sys.refresh_memory();
        networks.refresh(true);
        components.refresh(false);
        // Disk use moves slowly; statting every mount each second is wasteful.
        if tick % 10 == 0 {
            disks.refresh(true);
        }
        tick += 1;

        let elapsed = last.elapsed().as_secs_f64().max(0.001);
        last = Instant::now();
        let (mut down, mut up) = (0u64, 0u64);
        let real = networks.keys().any(|name| has_device(name));
        for (name, data) in &networks {
            if if real { has_device(name) } else { is_physical(name) } {
                down += data.received();
                up += data.transmitted();
            }
        }
        let temp = components
            .iter()
            .filter_map(|c| c.temperature())
            .filter(|t| t.is_finite() && *t > 0.0)
            .fold(None, |max: Option<f32>, t| {
                Some(max.map_or(t, |m| m.max(t)))
            });

        let mut seen = HashSet::new();
        let mut disk_list: Vec<Disk> = disks
            .iter()
            .filter(|d| {
                let fs = d.file_system().to_string_lossy().to_lowercase();
                d.total_space() >= 1 << 30 && !PSEUDO_FS.contains(&fs.as_str())
            })
            // One device mounted in several places is still one disk.
            .filter(|d| seen.insert(d.name().to_os_string()))
            .map(|d| Disk {
                name: d
                    .name()
                    .to_string_lossy()
                    .trim_start_matches("/dev/")
                    .to_owned(),
                mount: d.mount_point().to_string_lossy().into_owned(),
                kind: match d.kind() {
                    DiskKind::SSD => "SSD".into(),
                    DiskKind::HDD => "HDD".into(),
                    DiskKind::Unknown(_) => String::new(),
                },
                used: d.total_space().saturating_sub(d.available_space()),
                total: d.total_space(),
                health: None,
            })
            .collect();
        disk_list.sort_by(|a, b| b.total.cmp(&a.total));

        {
            let health = shared.health.read().unwrap();
            for disk in &mut disk_list {
                disk.health = smart::for_partition(&health, &disk.name).cloned();
            }
        }
        let (mem_used, mem_total) = (sys.used_memory(), sys.total_memory());
        let cpu = sys.global_cpu_usage();
        let (net_down, net_up) = (down as f64 / elapsed, up as f64 / elapsed);

        shared.snapshot.send_modify(|s| {
            s.host.clone_from(&host);
            s.uptime_secs = System::uptime();
            s.cpu = cpu;
            s.cores = sys.cpus().len() as u32;
            s.core_load = sys.cpus().iter().map(|c| c.cpu_usage().round()).collect();
            s.temp_c = temp;
            s.mem_used = mem_used;
            s.mem_total = mem_total;
            s.disks = disk_list;
            s.net_down = net_down;
            s.net_up = net_up;
        });
        shared.refresh_alerts();

        // History is kept at a coarser grain than the live view.
        if tick % HISTORY_EVERY == 0 {
            let megabits = |bytes_per_second: f64| (bytes_per_second * 8.0 / 1e6) as f32;
            shared.db.add_sample(&Sample {
                time: now(),
                cpu,
                mem: if mem_total == 0 {
                    0.0
                } else {
                    (mem_used as f64 / mem_total as f64 * 100.0) as f32
                },
                net_down: megabits(net_down),
                net_up: megabits(net_up),
                temp_c: temp,
            });
        }
    }
}

/// Whether an interface is hardware, or a virtual machine's stand-in for it.
/// A bridge, bond or VLAN on top of one carries the same traffic again.
fn has_device(name: &str) -> bool {
    std::path::Path::new("/sys/class/net")
        .join(name)
        .join("device")
        .exists()
}

/// Skips loopback and the virtual interfaces Docker and VPNs create, whose
/// traffic would otherwise be counted twice. Only for a machine that shows
/// no hardware, such as an LXC container.
fn is_physical(name: &str) -> bool {
    const VIRTUAL: &[&str] = &[
        "lo",
        "docker",
        "veth",
        "br-",
        "virbr",
        "tailscale",
        "tun",
        "tap",
        "wg",
    ];
    !VIRTUAL.iter().any(|prefix| name.starts_with(prefix))
}
