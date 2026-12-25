<div align="center">

# Hearth and Beacon

**Your home server and your home router, run from one friendly page each.**

Small Rust servers · WebAssembly frontends · one SQLite file · nothing hidden

[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
![Rust](https://img.shields.io/badge/rust-stable-orange.svg)
![Platform: Linux](https://img.shields.io/badge/platform-Linux-lightgrey.svg)

[Try it](#try-it-in-a-minute) · [Hearth](#hearth) · [Beacon](#beacon) · [Build](#build-and-run) · [Security](#security) · [Checks](#check-it)

<img src="docs/screenshots/hearth-home.png" alt="Hearth's home page: a mascot says all is good and one app is napping, beside live CPU, memory, storage and network tiles" width="100%">

</div>

- **Hearth** runs your home server: live health, Docker apps, an app store
  that reads CasaOS stores, logs, updates, alerts, files and a terminal.
  It runs apps on Docker Engine or on [Kiri](https://runkiri.com).
- **Beacon** makes a Linux box your home router: devices, firewall, Wi-Fi,
  DHCP and DNS with ad blocking, VPN, and every setting behind them.

Each is one small Rust server with a Rust and WebAssembly frontend and a
SQLite file. Neither hides what it does: Hearth's apps are ordinary Compose
files, and Beacon shows you the nftables, dnsmasq, hostapd and
systemd-networkd files your settings turn into.

| Hearth | Beacon |
| --- | --- |
| <img src="docs/screenshots/hearth-store.png" alt="Hearth's store: a grid of apps such as Jellyfin, Nextcloud and Vaultwarden, each with an Install button"> | <img src="docs/screenshots/beacon-overview-dark.png" alt="Beacon's overview in the Night theme: online, 8 devices home, live download speed, blocked ads and latency"> |
| <img src="docs/screenshots/hearth-app.png" alt="An app's page in Hearth: Jellyfin running, its CPU and memory, container, ports and storage"> | <img src="docs/screenshots/beacon-devices.png" alt="Beacon's device list: each device with its kind, address, maker, connection and speed, and a switch to block it"> |

## Try it in a minute

Both have a demo mode that touches nothing real: Hearth simulates Docker
and a handful of apps, Beacon simulates a home network of ten devices.

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version "$(sh scripts/build-web.sh --bindgen-version)"
sh scripts/build-web.sh
cargo build --release -p hearthd -p fake-docker -p beacond

target/release/hearthd --demo   # http://127.0.0.1:8787
target/release/beacond --demo   # http://127.0.0.1:8788
```

The first visit sets a password. [Build and run](#build-and-run) has the
real thing.

## Status

Hearth's everyday checks run against a simulated Docker (`fake-docker`).
`scripts/check-docker.py` is the run against a real engine. Beacon's
firewall rules and DNS settings are tested with real traffic in a real
kernel and a real dnsmasq, inside network namespaces. Nothing here has run
on a real router yet: the parts that drive systemd-networkd, hostapd, pppd,
WireGuard and `tc` are written from their documentation and are untested.
Expect to find problems on first contact, and read "Before Beacon touches a
real network" below.

Hearth is growing into a CasaOS-class home server manager, one phase at a
time; the plan and what each phase covers are in
[`docs/casaos-parity.md`](docs/casaos-parity.md).

## Layout

| Path | What it is |
| --- | --- |
| `crates/proto` | The messages servers and pages exchange (`net` is Beacon's) |
| `crates/kit` | Shared by the servers: SQLite, login, jobs, alerts, notifications |
| `crates/ui` | Shared by the pages: springs, mascot, toast, sheet, palette, login |
| `crates/hearthd`, `crates/web`, `web/` | Hearth: server, frontend, page |
| `crates/beacond`, `crates/beacon-web`, `web-net/` | Beacon: server, frontend, page |
| `crates/hearth-priv` | Hearth's privileged helper: the one way it changes the machine as root |
| `crates/fake-docker` | A stand-in `docker` for Hearth's demo mode and tests |
| `catalog/` | Hearth's bundled app catalog, in CasaOS app-store layout |
| `scripts/` | Build, check and screenshot scripts |

Motion is [weave-motion](https://github.com/maxmaster55/weave-motion) springs,
outlines morph with `weave-geometry`, charts are
[weaver-charts](https://github.com/maxmaster55/weaver-charts), icons are
[weaver-icons](https://github.com/maxmaster55/weaver-icons), and both
pages' mascot is [material-mascot](https://github.com/maxmaster55/material-mascot)'s
`mascot-core`, painted on a canvas in the theme's colour.

## Install on a server

On Debian, Ubuntu or Raspberry Pi OS (amd64 or arm64), as root:

```sh
curl -fsSL https://raw.githubusercontent.com/maxmaster55/hearth/main/scripts/install.sh | sudo sh
```

It installs Docker Engine unless Docker already runs, the tools the disk
and share pages use (Samba, mergerfs, udevil, rclone and the like), and Hearth's
latest release. `hearthd` runs as the `hearth` system user under
`hearthd.service`, on port 80, or 8787 when 80 is taken; its root helper
runs under `hearth-priv.socket`. Terminal, files, power and disks stay off,
and the script prints how to turn power or disks on. `--engine kiri` drives
[Kiri](https://runkiri.com) instead of Docker, and `--print-unit` shows the
unit this machine would get without changing anything.

Settings looks for a new release once a day and installs it when you say
so: the download must match its published sha256, the old binary is kept
as `hearthd.prev`, and Hearth restarts into the new one. Pre-releases are
skipped. `hearth-uninstall` removes Hearth and keeps its data;
`--purge` deletes `/var/lib/hearth` as well, never `/DATA`.

`sh scripts/release.sh` builds the release tarball for this machine.

## Build and run

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version "$(sh scripts/build-web.sh --bindgen-version)"

sh scripts/build-web.sh        # both frontends -> web/pkg and web-net/pkg
cargo build --release -p hearthd -p fake-docker -p beacond

target/release/hearthd         # http://127.0.0.1:8787
target/release/beacond         # http://127.0.0.1:8788
```

Run them from the project root, or pass `--web`. To try either without
touching anything real, add `--demo`: Hearth simulates Docker, Beacon
simulates a home network of ten devices.

The first visit sets a password. From another machine it also asks for the
six-digit setup code the server prints at start. Both have four themes,
Night being the dark one; until you pick, they follow your system's
light or dark setting.

## Hearth

<p>
<img src="docs/screenshots/hearth-home-dark.png" alt="Hearth's home page in the Night theme" width="66%">
<img src="docs/screenshots/hearth-home-phone.png" alt="Hearth's home page on a phone" width="24%">
</p>

- **Home.** CPU, memory, storage, network and temperature, live. Alerts for
  what needs you. Pinned apps. History for the last hour, day or week.
- **Apps.** Every Compose project and container, with a switch each. An
  app's page has its containers, ports, storage, environment (secrets
  masked), CPU and memory, live logs, restart, update, back up, and its
  compose file to edit.
- **Store.** One-click installs from a catalog of compose files. You see,
  and can change, the file before it is written. Add more stores by URL
  (a CasaOS app store zip, such as the official one or Big Bear's) or by a
  folder on the server; they are downloaded again twice a day. Custom
  install takes a pasted compose file or `docker run` line, and Clone
  copies an installed app under a new name.
- **Updates.** Compares each image with its registry without pulling, and
  offers a store's new compose file for an app installed from it (never
  over a file you edited).
- **Backups.** An app's folder, compose file and data, and its folder in
  `/DATA/AppData`, by hand or every day or week, and restored from the app
  page in one click. A scheduled one that fails is an alert.
- **Second copy of backups.** Every backup is also copied to another disk, a
  network share or a cloud drive you choose in Settings, tried again every
  hour while that fails, and alerted about. An app can be brought back from
  a copy alone, also on a reinstalled server.
- **Alerts.** A disk filling up, a failing drive, high temperature, an app
  that crashed. Shown on Home and, if you give an address, pushed through
  ntfy or a webhook.
- **Storage.** Every disk, with SMART health when `smartctl` can read it.
  With `--allow-mount`: mount, pool, format, SMB shares for named people or
  guests, shares on other machines, and Dropbox, Google Drive or OneDrive
  mounted through rclone and opened in Files.
- **Files.** Browse, upload, and download the folder you give with
  `--files`. Select several to copy, move (also to another disk), delete,
  or download as one zip. Edit text files, look at pictures, see a
  folder's size, and find a file by name. A share link lets someone
  download a file or folder without logging in, for 1 to 7 days, read-only
  unless you let it take uploads, and you can revoke it.
- **Terminal, Power.** Off unless you start `hearthd` with their flags.
- **Go anywhere.** Ctrl+K (Cmd+K) jumps to any app or page.

| Apps | Storage |
| --- | --- |
| <img src="docs/screenshots/hearth-apps.png" alt="Hearth's app list: every Compose project and container with a switch each"> | <img src="docs/screenshots/hearth-storage.png" alt="Hearth's storage page: each disk with how full it is"> |

| Flag | Default | Meaning |
| --- | --- | --- |
| `--bind ADDR` | `127.0.0.1:8787` | Address to listen on |
| `--web DIR` | `./web` | Folder with `index.html` and `pkg/` |
| `--data DIR` | `~/.local/share/hearth` | Database, stacks and backups |
| `--stacks DIR` | `DATA/stacks` | One sub-folder with a compose file per app |
| `--data-root DIR` | `/DATA` if it exists, else `DATA/DATA` | Where app data lives. Missing bind sources below it are created at install; anything else missing is refused |
| `--catalog DIR` | `./catalog` | Bundled app catalog, always the first store |
| `--docker PATH` | `docker` | Docker executable |
| `--docker-host URI` | the CLI's own | Engine socket, set as `DOCKER_HOST`; `unix:///run/kiri/docker.sock` is Kiri |
| `--docker-fallback-host URI` | `unix:///var/run/docker.sock` | Docker Engine for files Kiri refuses; only used when the main engine is Kiri |
| `--demo` | off | Simulate Docker with `fake-docker` |
| `--import-casaos DIR` | off | Report how CasaOS's apps would be adopted, then exit; with `--apply`, adopt them |
| `--allow-terminal` | off | Web terminal on the host and in containers |
| `--files DIR` | off | File browser confined to `DIR` |
| `--allow-power` | off | Restart and shut down from the UI, through `hearth-priv` (below) |
| `--allow-mount` | off | List disks, mount and unmount them, join them into a mergerfs pool at the data root (each change undone unless kept within a minute), turn USB auto-mount on or off, share folders over SMB, connect to shares on other machines, and mount cloud drives, through `hearth-priv` |
| `--agent-url URL`, `--agent-key-file FILE` | off | An Agent page: a chat with an agent that Hermes runs, see [`agent/README.md`](agent/README.md) |
| `--app-domain NAME` | off | Give each app a name, `<app id>.NAME`, in the machine's nginx, through `hearth-priv`, and open apps there (below) |

A new install uses the compose file's `name` as the stack folder, the Compose
project name, and `AppID`. An app installed by an older Hearth used the
catalog folder name instead. When those differ, the store still shows that
app as installed and will not install it again, so a second copy is not
started. The existing folder stays where it is: renaming it would change
the Compose project.

With Kiri as the engine, the store checks each compose file against what
Kiri refuses (a network driver other than bridge, a port that is not TCP or
UDP, a mount type other than bind, volume or tmpfs, a volume driver other
than local, a GPU). Such a file is installed on Docker Engine at
`--docker-fallback-host` instead, and the store says so before you install;
if Docker Engine is not answering there, it cannot be installed. An app stays
on the engine it was installed on.

**Moving from CasaOS.** `hearthd --import-casaos /var/lib/casaos` prints
what it would adopt and changes nothing. Each app keeps its Compose project
name, so its running containers are taken over rather than recreated; an app
whose project name Hearth cannot use, or which keeps data next to its compose
file, is skipped with the reason (use `--adopt-in-place` for the latter).
Store URLs from `/etc/casaos/app-management.conf` are added. Run it again
with `--apply` to do it: running apps keep running and stopped apps stay
stopped. The exit code is 1 when anything was skipped. Leave
CasaOS installed but stopped until `/DATA` mounts at boot without it.

CasaOS keeps its compose files readable by root only, and an installed
Hearth runs as `hearth`, so import a copy that `hearth` owns, with the flags
of `ExecStart` in `hearthd.service`:

```sh
sudo install -d -m 0700 -o hearth -g hearth /var/lib/hearth/casaos-import
sudo cp -r /var/lib/casaos/apps /var/lib/hearth/casaos-import/
sudo chown -R hearth:hearth /var/lib/hearth/casaos-import
sudo -u hearth hearthd --data /var/lib/hearth --docker-host unix:///var/run/docker.sock \
    --import-casaos /var/lib/hearth/casaos-import --casaos-conf /etc/casaos/app-management.conf
```

An app whose file uses `$PUID` or `$PGID` ran as 1000:1000 under CasaOS and
gets the `hearth` user's ids the next time it is recreated; the report names
each one, and writing the ids into its file keeps them.

**Root work goes through `hearth-priv`.** `hearthd` itself never runs as
root. Restarting the machine, mounting disks, pooling them (and, as it arrives,
Samba) is asked of a small helper that systemd starts as root for each
request on `/run/hearth/priv.sock`, a socket only the `hearth` group can
open. The helper takes a typed request, never a program or unit text,
checks it against the machine as it is now, and refuses anything else. To
set it up, install the binary as `/usr/local/bin/hearth-priv`, copy
`scripts/hearth-priv.socket` and `scripts/hearth-priv@.service` to
`/etc/systemd/system/`, run `systemctl enable --now hearth-priv.socket`,
and write `/etc/hearth/helper.conf` as root (mode `0644`):

```
data_root = /DATA
stacks = /var/lib/hearth/stacks
allow_power = true
```

Power works only when both `--allow-power` and `allow_power = true` are set.
USB auto-mount needs the `udevil` package, which brings `devmon`. A pool
needs `mergerfs`, and the data root must be empty (or already a mergerfs
pool, such as CasaOS's) when it is first made.
`/etc/hearth` must be `root:root 0755`, or the helper ignores the file. The
helper mounts, shares and pools only under `/mnt/hearth` and the data root,
and only where every folder above is owned by root and writable by nobody
else, so keep the data root itself `root:root 0755` and give `hearth` the
folders inside it (such as `AppData`). Mounts always get `nosuid,nodev`.
Sharing folders needs `samba`, and connecting to another machine's share
needs `cifs-utils`. A remote share's login is kept in a 0600 file in the
data folder, not in the database. Cloud drives need `rclone` and `fuse3`, and
an app you make with the provider (the Storage page shows the return address
to give it); its client id, secret and token are kept only in
`/var/lib/hearth/rclone/<name>.conf` (0600), one file per drive. Samba shares and passwords are only for accounts you add to the
`hearth-share` group (uid 1000 and up), never root, so Hearth cannot reset
anyone else's password. Shares, pools and mount points on a network or FUSE
file system are refused for pool members and mount points, since a server
elsewhere controls those folders.

The user running `hearthd` needs to be allowed to run `docker`. Drive health
needs `smartctl` and permission to read the drives. A backup is the app's
whole folder, and its own folder under the data root (`/DATA/AppData/<id>`)
when its file uses that, taken while it is stopped. Docker volumes and folders
elsewhere, such as `/DATA/Media`, are not in it; Hearth names them when it
takes one. The app page takes one by hand or
every day or week (the newest 7 are kept), and restores one in a click: each
folder in it is set aside, the backup's is put in its place, the app is
started, and if it does not start the old folders come back. Files an app's containers
wrote as another user (root, a database's own user) are backed up, restored
with their owners, deleted with the app's data, or have folders created among
them, as root in a throwaway `busybox:1.36` container on the app's engine.
That happens only when the plain way is refused; the image is pulled the
first time it is needed.

### A second copy of backups

Backups are in Hearth's data folder, so on their own they are lost with that
disk. Settings, Second copy of backups, offers what is mounted under `/mnt`
or `/media`, the data root when it is a disk of its own, and the connected
cloud drives. A partition of the disk the backups are on is not offered.
In that place, `hearth-backups/<host name>-<six digits>/` has the newest 7
archives of each app. When you choose a place, and after every backup, the
newest backup of each app is copied there if it is not there yet.

- **The copies are not encrypted.** They hold the apps' data and passwords.
- A disk must be mounted: Hearth never writes to the empty folder a missing
  one leaves. A disk mounted on the Storage page is not mounted again after a
  restart unless you add it to `/etc/fstab`; until it is, Hearth alerts you.
- A cloud drive is written with `rclone` directly, so a copy only counts once
  it is uploaded. The drive need not be mounted.
- After reinstalling Hearth, choose the same place again. Apps with a copy
  there that are not installed are listed with Bring back; an installed app's
  own page lists its copies. On a network share, the old folder must be
  readable by the `hearth` user; on a local disk Hearth takes it over.
- If the `hearth` user has another id than before, the files of an app that
  runs as `$PUID` keep the old one; `chown` its data folder to `hearth` if it
  cannot write.
- What a backup leaves out (Docker volumes, folders such as `/DATA/Media`) is
  not in the copy either.

### A name for every app

With it on, the app `hermes` on a server named under `homeserver` is at
`http://hermes.homeserver/`, and its Open link goes there instead of to
`http://homeserver:<port>/`. Hearth writes one nginx file,
`/etc/nginx/conf.d/hearth-apps.conf`, with one `server` per app that has a
port and an id made of lowercase letters, digits and hyphens. It passes
everything on to the app's port, WebSockets and large uploads included. The
file is written again when an app is installed or removed or its port
changes, not when an app starts or stops; a stopped app's name answers with
nginx's 502 until it is started. nginx checks every change (`nginx -t`)
before it is loaded, and a change it refuses is put back and shown once in
the activity log.

It takes two switches, like power and disks: `--app-domain homeserver` on
`ExecStart` in `hearthd.service`, and in `/etc/hearth/helper.conf`

```
allow_proxy = true
app_domain = homeserver
```

The helper uses only the domain in its own file. Also:

- nginx must be installed and own port 80, so `hearthd` listens on another
  port (`--bind 0.0.0.0:8787`). Hearth only adds its file to nginx's
  `conf.d`; a file of that name that Hearth did not write is never replaced.
- DNS must send `*.homeserver` (every name under the domain) to the server:
  a wildcard record on your router or DNS server. Hearth does not set it up.
- Turning it off again (dropping the flag) leaves the last file in place;
  delete `/etc/nginx/conf.d/hearth-apps.conf` and reload nginx to remove the
  names.

## Beacon

<p>
<img src="docs/screenshots/beacon-overview.png" alt="Beacon's overview page" width="66%">
<img src="docs/screenshots/beacon-overview-phone.png" alt="Beacon's overview on a phone" width="24%">
</p>

- **Overview.** Whether the internet is up, how fast it is going, latency,
  what was used today, who is using the most right now, and each connection
  the router has.
- **Devices.** Everything that has joined, by name, maker and kind. Per
  device: block it, reserve its address, give it a bedtime, limit its
  speed, wake it. A device you have not seen before raises an alert.
- **Firewall.** Port forwards, your own rules between zones (home,
  internet, guest, VPN, the router), and the built-in rules in words.
- **Settings.** Internet (automatic, fixed address or PPPoE; MTU, IPv6),
  the home network and the addresses it hands out, DNS with blocklists and
  local names, Wi-Fi with a guest network, WireGuard VPN with QR codes,
  fair sharing (SQM), a dynamic name, static routes, diagnostics, alerts,
  backup and earlier versions.
- **Remote server.** Sends the whole home, or the devices you choose,
  through a server you rent elsewhere. See
  [below](#going-out-through-a-remote-server).
- **Go anywhere.** Ctrl+K (Cmd+K) jumps to any device, page or section.

| Firewall | Settings |
| --- | --- |
| <img src="docs/screenshots/beacon-firewall.png" alt="Beacon's firewall: port forwards, rules between zones, and how changes cannot lock you out"> | <img src="docs/screenshots/beacon-settings.png" alt="Beacon's settings: internet, home network, DNS, Wi-Fi, VPN and more"> |

### Changes cannot lock you out

Nothing you change touches the system until you press **Apply**. Beacon
then loads the new settings and gives you a minute to press **Keep**. If
the change cut you off from the router, nobody presses Keep, and the
earlier settings come back by themselves. Every kept change is saved as a
version you can load again.

### How it changes the machine

| What | How |
| --- | --- |
| Ports, bridges, addresses, WireGuard | Units in `/run/systemd/network`, then `networkctl reload` |
| Firewall, NAT, forwards, per-device rules | One nftables table, `inet beacon`, replaced as a whole |
| DHCP, DNS, blocking | A `dnsmasq` that `beacond` runs and restarts if it dies |
| Wi-Fi | A `hostapd` that `beacond` runs |
| PPPoE | A `pppd` that `beacond` runs |
| Fair sharing | `tc` with CAKE on the internet port and the home bridge |
| Remote server | A `sing-box` that `beacond` runs, a `beacon-tun` device, and routing rules 3050 and 3051 with table 3050 |

Beacon only ever touches its own table and its own units, so other rules on
the machine (Docker's, for one) stay as they are. The units live in `/run`,
which is cleared at boot: remove Beacon and restart, and the machine is as
it was. `beacond` puts the kept settings back each time it starts, so run
it as a system service.

On a machine with Docker, Docker sets the kernel's forwarding policy to
drop. Beacon adds a chain to Docker's `DOCKER-USER` so home traffic still
passes; its own table still decides what is allowed. Ports that Docker
publishes stay reachable from the internet, as on any Docker host, but not
from the guest network.

`beacond --render DIR` writes the files your settings turn into without
applying anything; add `--config FILE` to render a settings export.

| Flag | Default | Meaning |
| --- | --- | --- |
| `--bind ADDR` | `127.0.0.1:8788` | Address to listen on |
| `--web DIR` | `./web-net` | Folder with `index.html` and `pkg/` |
| `--data DIR` | `/var/lib/beacon` as root, else `~/.local/share/beacon` | Database and generated files |
| `--demo` | off | Simulate a home network; nothing real is touched |
| `--render DIR` | | Write the generated files to `DIR` and exit |
| `--config FILE` | | With `--render`: use this settings export |

It needs `systemd-networkd`, `nft` and `dnsmasq`; `hostapd` and `iw` for
Wi-Fi, `wg` to show who is connected to the VPN, `tc` for fair sharing,
`pppd` for PPPoE, `sing-box` for the remote server. Settings, Diagnostics
lists which are missing.

### Going out through a remote server

Websites then see that server's address instead of yours, and your provider
sees one encrypted connection. (The VPN is the other direction: it lets
your phone into the home from outside.)

1. On the server, a small Debian or Ubuntu one with systemd:

   ```sh
   curl -fsSL https://raw.githubusercontent.com/maxmaster55/hearth/main/scripts/beacon-server.sh | sudo sh -s -- --sni www.example.com
   ```

   `--sni` is the website the connection should look like. Choose one that
   supports TLS 1.3. The script installs
   [sing-box](https://sing-box.sagernet.org) (checked against a pinned
   checksum), makes keys that exist only there, and prints a link.
2. On the router, install sing-box too: the same command with
   `--install-only` in place of `--sni` and its site.
3. In Beacon: Settings, Remote server, Paste a link, Test the connection.
   Switch it on, then Apply.

| Kind | What the line shows | The server needs |
| --- | --- | --- |
| VLESS with REALITY | A visit to the site you chose | Nothing but the script above |
| VLESS over WebSocket and TLS | A visit to your own site, also behind a CDN | A domain and a certificate |
| Trojan | A visit to your own site | A domain and a certificate |
| SSH | SSH | An account. No UDP, so some calls and games do not work |

When the server stops answering, the devices that use it have no internet
until it is back, and nothing leaves with your own address. You can choose
the normal way out instead. Lookups go through the server too, after
Beacon's blocking. The devices that use it get no IPv6 internet. The
router's own traffic, such as blocklists, takes the normal way.

It hides your address and which sites you visit from your provider and the
sites. It is not anonymity: whoever runs the server's data centre can see
where its traffic goes, and sites you log in to still know you. Some
countries and providers restrict such tunnels, so check the rules where you
and the server are.

`check-net-tunnel.py` tests all of this with real sing-box traffic for
REALITY, between pretend machines. It has not been run over the real
internet or on router hardware, and the other three kinds have not been
tried against a real server.

### Before Beacon touches a real network

- Run `beacond` as root. Without root it shows the network and applies nothing.
- Make sure nothing else manages the ports you give it. On a machine with
  NetworkManager, mark them unmanaged first.
- Do the first apply with a screen and keyboard on the machine, or over a
  port you are not handing to Beacon. `check-net-apply.py` tests applying and
  undoing with the real systemd-networkd (255), but between pretend ports,
  not on real network cards or Wi-Fi.
- If you reach the machine from the internet side (SSH, or this page), add
  a firewall rule that allows it before you apply: the internet side is
  closed by default.
- Look at the files first: Settings, Backup and versions, "What Beacon writes".

## Security

- **Login.** Hearth has named people, each an admin; Beacon has one admin
  password. Passwords are stored as Argon2 hashes. Sessions
  last 30 days, survive restarts, and are stored hashed. Five wrong
  passwords lock logins for a minute. Hearth and Beacon use separate cookies.
- **No HTTPS built in.** On a network you do not fully trust, put a reverse
  proxy with TLS in front, or the password crosses the network in the clear.
- **Hearth's risky features are opt-in.** A web terminal is a shell as the
  user running `hearthd`; with Docker access that is as good as root.
- **Hearth's root work is one narrow door.** `hearth-priv` takes a fixed
  list of operations, re-reads the disks and mounts itself, refuses `..`,
  option-like names and unknown fields, and never logs a password.
  `/etc/hearth/helper.conf` turns power, disks and self-update on or off.
  Self-update lets the `hearth` account replace `hearthd`, which runs as
  `hearth` anyway; it never replaces the helper.
- **Beacon runs as root**, and so do the dnsmasq, hostapd and sing-box it
  starts.
  Its page is reachable from the home network and the VPN, never from the
  internet side.
- **Keys.** The router's WireGuard key never leaves the server except in a
  settings export. A VPN device's key is shown once, when you add it, and
  is not stored.
- **The remote server's login** is stored on the router in files only root
  can read, and is in a settings export. The page shows an SSH private key
  to nobody once it is saved.

To start Hearth's logins over, stop the server, run
`sqlite3 <data>/hearth.db "DELETE FROM users"`, and start it again: the
next visit names the first person. For Beacon, run
`sqlite3 <data>/beacon.db "DELETE FROM meta WHERE key = 'password_hash'"`.

## Check it

```sh
cargo test --workspace --exclude hearth-web --exclude beacon-web
python3 scripts/check-server.py       # hearthd end to end, against fake-docker
python3 scripts/check-docker.py --docker-host unix:///var/run/docker.sock
python3 scripts/check-web.py          # Hearth's page in headless Firefox
python3 scripts/check-net-server.py   # beacond end to end, in demo mode
python3 scripts/check-net-web.py      # Beacon's page in headless Firefox
python3 scripts/check-net-rules.py    # Beacon's rules, with real traffic
sudo python3 scripts/check-net-apply.py  # beacond for real, in namespaces: apply, undo, restart
sudo python3 scripts/check-net-tunnel.py  # the remote server, with real sing-box traffic
sh scripts/check-install.sh           # the installer's unit and checks, changing nothing
sudo python3 scripts/check-samba.py --yes  # shares and accounts on real Samba
```

`check-docker.py` installs, starts, stops, reads logs, checks for updates,
backs up and removes a small app on a real engine (container inspect, stats,
`logs --follow`, and a host-network app). It skips only when that engine
is absent; `--require` makes the skip a failure. The same script with
`--docker-host unix:///run/kiri/docker.sock` is the Kiri run. With
`busybox:1.36` the update check only shows that a current image stays
unmarked.

A pull request that changes how Hearth talks to an engine is merged only
with a pasted `--require` log for each engine: Docker Engine, and Kiri at
`unix:///run/kiri/docker.sock`. A skip does not count.

The screenshots in `docs/screenshots` come from the demo servers:
`node scripts/screenshots.mjs` (Node and Playwright with Chromium) takes
them again after a UI change.

`check-net-rules.py` needs `nft` and `dnsmasq` but no root: it builds a
provider, a router, a PC and a camera out of network namespaces, loads the
generated rules into the kernel, and checks what gets through. The browser
checks save screenshots to `--out`. `check-web.py`'s headline check reads
the machine it runs on, so it fails on one that is running hot.

## Not built

- Hearth: several servers in one UI, roles, two-factor
  login, a reverse proxy with HTTPS, VMs, RAID or ZFS.
- Beacon: UPnP, several internet connections with failover, VLANs, DNS over
  TLS, traffic history per device, a second Wi-Fi band at once.

## API

Both daemons are driven by a JSON + WebSocket API, usable from scripts and
apps with a bearer token. See [docs/api.md](docs/api.md).

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md), and [SECURITY.md](SECURITY.md) for
reporting vulnerabilities. This project follows the
[Contributor Covenant](CODE_OF_CONDUCT.md).

## Licence

[MIT](LICENSE).
