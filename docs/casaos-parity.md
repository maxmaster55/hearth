# CasaOS parity for Hearth

Hearth becomes a CasaOS-class home server manager: apps, files, disks, shares, accounts, and a way to install and update Hearth itself. It stays software installed on an existing Linux system. It does not become an operating-system image.

This document is the design. It does not change runtime behavior. Implementation follows the phases below, one pull request each, and each of those pull requests is reviewed by a different model than the one that wrote it.

Sources were read from the default branches of the IceWhale repositories on 17 November 2026, plus this repo as it stands on `main`. Where a behavior comes from a file, the file is named.

## Scope

**In scope.** The CasaOS product surface: app stores and third-party store sources, install / configure / update / uninstall, custom install from a compose file or a `docker run` command, the file manager, disks and merge storage, USB auto-mount, Samba and remote shares, accounts, the dashboard, system settings that belong to the manager, notifications, remote access as CasaOS actually offers it, and the installer, uninstaller, systemd service, supported machines, and self-update of the manager.

**Out of scope, by owner decision.** ZimaOS as a disk image: the bootloader, the OS image, flashing, and updating the base operating system. Hearth does not replace Debian or Ubuntu. It runs on them, the way CasaOS does (`IceWhaleTech/get` `casaos.sh`, systemd unit `casaos.service`).

Also out of scope, because they belong to that OS product or to a closed client rather than to the CasaOS services:

- RAID 0/1/5/6, JBOD, and ZFS pool management (`IceWhaleTech/ZimaDocs` `source/zimaos/features.md`, `raid-options.md`). CasaOS pools disks with mergerfs, and that pool is in scope. Hearth's README already lists RAID and ZFS under "Not built"; they stay there.
- ZimaClient peer-to-peer remote access, phone backup, and the Photos / AI-search apps (`source/zimaos/remote-access.md`, `phone-backup.md`, `photos.md`, `zimaos-search.md`).
- Virtual machines (`source/zimaos/zvm-next-virtual-machines-community-preview.md`). Hearth's README already lists VMs under "Not built".
- A built-in TLS certificate manager. CasaOS listens over HTTP and tells the admin to put TLS in front; Hearth's README says the same and that stays.
- One UI for several servers, and two-factor login. Both are in Hearth's "Not built" list, and neither showed up in the CasaOS route tables below.
- CasaOS-Gateway and CasaOS-MessageBus as separate processes. Hearth is one process. Those two services exist so CasaOS can be several processes. Copying them would split what `hearthd` already does in-process.

ZimaOS software features that are the same job as CasaOS (compose import, store, SMB with accounts, cloud drives, file share links, app logs and a terminal) are covered below where the CasaOS services already do them, or called out where only ZimaOS documents them.

## What was read

| Area | Where |
| --- | --- |
| Product claims, platforms, install and update commands | `IceWhaleTech/CasaOS` `README.md`, `CHANGELOG.md` |
| Installer, uninstaller, architectures, dependencies, systemd unit, udevil | `IceWhaleTech/get` `casaos.sh` |
| Files, Samba, ZeroTier, SSH, system update, power, search | `IceWhaleTech/CasaOS` `route/v1.go`, `route/v1/system.go`, `route/v1/samba.go`, `route/v2.go`, `service/shares.go` |
| App lifecycle and stores | `IceWhaleTech/CasaOS-AppManagement` `api/app_management/openapi.yaml`, `route/v1.go`, `route/v2/appstore.go`, `route/v2/convert.go`, `service/appstore.go`, `common/constants.go`, `common/fixtures/sample.docker-compose.yaml`, `build/sysroot/etc/casaos/app-management.conf.sample` |
| Disks, USB, mergerfs, generic mount | `IceWhaleTech/CasaOS-LocalStorage` `route/v1.go`, `api/local_storage/openapi.yaml` |
| Accounts | `IceWhaleTech/CasaOS-UserService` `route/v1.go` |
| API gateway (architecture only) | `IceWhaleTech/CasaOS-Gateway` `README.md`, `route/management_route.go` |
| Events between CasaOS processes | `IceWhaleTech/CasaOS-MessageBus` `README.md` |
| Store on-disk layout, `x-casaos`, v1 zip and v2 `dist/` | `IceWhaleTech/CasaOS-AppStore` `README.md`, `category-list.json`, `recommend-list.json`, `docs/specs/compose-and-x-casaos.md`, `docs/specs/store-config.md`, `docs/quick-start/repository-structure.md`, `docs/migration/overview.md`, `docs/guides/third-party-store-guide.md` |
| Custom install from the UI | `IceWhaleTech/CasaOS-UI` release notes (v0.4.17: import from an app file or a `docker run` command) and `src/components/Apps/AppSection.vue` |
| Development checklist (USB, mergerfs, Samba, files, cloud, CasaConnect) | `https://wiki.casaos.io/en/contribute/development` |
| ZimaOS feature map, used only to draw the boundary above | `IceWhaleTech/ZimaDocs` `source/zimaos/features.md` and the page list under `source/zimaos/` |
| Hearth today | This repo's `README.md`, `catalog/`, `crates/hearthd`, `crates/web`, `crates/kit`, `crates/proto`, `crates/fake-docker`, `scripts/check-server.py`, `scripts/check-web.py` |
| Kiri, the default engine | [runkiri.com](https://runkiri.com), [Kiri on Linux](https://docs.runkiri.com/linux/), [Moving from Docker Desktop](https://docs.runkiri.com/docker/migrate/) ("Differences to expect"), [Containers](https://docs.runkiri.com/docker/containers/), [Networks and ports](https://docs.runkiri.com/docker/network/), [Volumes and mounts](https://docs.runkiri.com/docker/storage/). Read 17 November 2026 |

CasaOS is several services behind one UI. The user-facing behavior was taken from the route tables and the app-store spec, not from the README's six marketing bullets.

## Decisions

These are settled for the phases below. Open points are in [Open questions](#open-questions), not here.

1. **Hearth is a service on the host's Linux, not an OS.** The installer refuses to touch the bootloader, the package manager's kernel, or the distro's own upgrade path. Self-update replaces the `hearthd` binary and the web assets, then restarts the Hearth unit.
2. **One product process, plus the privileged helper in decision 23.** No Gateway and no MessageBus. Live updates stay on the WebSocket `hearthd` already broadcasts (`crates/hearthd/src/ws.rs`, `crates/proto/src/lib.rs`).
3. **One `docker` CLI, pointed at a socket.** Hearth already shells out to the binary named by `--docker` (`crates/hearthd/src/docker.rs`). That stays the only client. The engine behind it is chosen by `DOCKER_HOST` on that one process, which is how the Docker CLI and Kiri's CLI already select an engine. There is no engine trait, no plugin interface, and no Docker HTTP library. `fake-docker` keeps substituting the binary in tests. A second client would bypass `fake-docker` and fork every call.
4. **The compose file stays the contract the admin confirms.** CasaOS also stores a compose file per app. Hearth already shows it before install and writes it unchanged (`crates/web/src/store.rs`, `crates/hearthd/src/ops.rs`). Structured `x-casaos` fields are for display and for opening the UI. They are not a second copy of the ports and volumes.
5. **Official compose files are installed unchanged.** No rewriting of `/DATA` or `$AppID`. Hearth injects `AppID`, `PUID`, `PGID`, and `TZ` into the compose environment (`crates/hearthd/src/main.rs`, `compose`). `PUID` and `PGID` are the uid and gid of the `--data` directory, read from its metadata, and `1000:1000` when that read fails or the build is not Unix. That is the code today, not a hardcoded service-account id.
6. **The merged pool's default mount is `/DATA`.** That is the mount point in the LocalStorage OpenAPI examples and the bind path in `CasaOS-AppManagement` `common/fixtures/sample.docker-compose.yaml`. An official app file only works if that path exists.
7. **Samba shares are not world-writable as root.** CasaOS writes `force user = root`, `guest ok = Yes`, and `create mask = 0777` (`CasaOS` `service/shares.go`). Hearth will not copy that. A share lists `valid users` from the Hearth accounts granted that share. Guest access is off unless the admin turns it on for that share. The generated file is a drop-in included from the distro's `smb.conf`.
8. **Store archives are unpacked in Rust, not by shelling out to `unzip`.** A zip can contain `../` paths. The `zip` crate is the one new dependency this plan adds, justified there and nowhere else until a later phase finds a real gap. HTTP downloads use `ureq`, which `crates/kit` already uses for notifications.
9. **Accounts are additional admins, not roles.** CasaOS-UserService exposes register, login, profile, password, avatar, and delete (`route/v1.go`). It does not expose roles. Hearth grows the same shape. `crates/kit` keeps the session cookie, Argon2, and lockout, and grows a way to hash and check a password that is not the single global hash, so Beacon's one-admin login stays as it is.
10. **Remote access stays an external reverse proxy or VPN.** CasaOS proxies ZeroTier at `/v1/zt/*` (`route/v1.go`). Embedding ZeroTier, or a ZimaClient-style tunnel, is a second product. The installer documents a reverse proxy for TLS. The service itself listens on the LAN port in decision 15.
11. **English catalog text.** `Meta::parse` already prefers `en_us`, `en_US`, `en_GB`, then `custom` (`crates/hearthd/src/apps.rs`). The UI is not translated in this plan.
12. **The dashboard does not grow a widget editor.** CasaOS's "widgets" are the resource tiles and the app grid. Hearth's Home already shows CPU, memory, disks, network, temperature, alerts, pins, and history (`README.md`, `crates/web/src/home.rs`, `crates/web/src/lib.rs`). New facts (a USB disk, a share, an update) appear on those existing surfaces.
13. **Destructive disk actions are their own phase and require the admin to type the device name.** Mounting an existing filesystem comes first. Creating a mergerfs pool comes next. Formatting a partition comes last, and never as part of another change.
14. **A real engine is a gate, and it is phase 0's own pull request.** Hearth has only run against `fake-docker` (`README.md` Status). The phase 0 pull request includes a non-skipped run of `scripts/check-docker.py` against Docker Engine and a non-skipped run with `DOCKER_HOST=unix:///run/kiri/docker.sock`. A skip does not count. Phases 1, 1b, 2, 2b, and 3 do not start until that pull request has those two runs. Later phases that start containers extend the same script; they do not reopen the gate.
15. **The installed unit listens on port 80 when it is free, otherwise 8787.** `install.sh` probes TCP 80 the way `casaos.sh` `Check_Port` does. If nothing is listening, the unit binds `0.0.0.0:80`. If 80 is taken, it binds `0.0.0.0:8787` and the script prints which one it chose. The UI does not change the port afterward.
16. **The first installer ships amd64 and arm64 only.** Those cover a PC, a NUC, and a 64-bit Raspberry Pi, the machines the CasaOS README marks as tested. The script still recognizes armv7 and riscv64, and exits with a clear sentence when the release tarball does not include that architecture. It does not download a missing build.
17. **A share link works without a Hearth login.** The token is 32 bytes from the OS random source, so the URL is unguessable. Only the SHA-256 of the token is stored, the same way session cookies are stored (`crates/kit/src/auth.rs`). Every link has an expiry (default 1 day, maximum 7) and a revoke button that deletes the hash. The link is read-only unless the admin turns on write for that one link. A read-only link can download the file or the folder and cannot upload, rename, or delete.
18. **Each Hearth user is a Samba user, and the passwords stay in step.** Setting or changing a Hearth password also sets the Samba password, in the same action. The password is passed to `smbpasswd -s` on stdin. It is never placed on the command line, written to a log, or stored in SQLite. SQLite keeps the Argon2 hash only, which cannot be turned back into a Samba password, so an account that already exists is synced the next time that person sets a password. The Unix account for that name has a locked password and `nologin` as its shell, so the Samba password does not become an SSH login. Removing a Hearth user runs `smbpasswd -x` for that name. A failed `smbpasswd` rolls back the Hearth password change, so the two cannot diverge quietly.
19. **Cloud drives get OAuth screens in Hearth for Dropbox, Google Drive, and OneDrive.** rclone does the storage work underneath. Hearth does not add a Dropbox, Google, or Microsoft SDK. The screen redirects to the provider, receives the code at `/api/cloud/<provider>/callback`, and exchanges it with `ureq`. The refresh token is written only into an rclone config via `rclone config create`, mode `0600`, under the Hearth data directory. SQLite stores the remote's name and provider, not the token. Mounting is `rclone mount` under a systemd unit. The admin pastes a client id and secret once per provider, into that same `0600` config. rclone's own client credentials are not copied into this repo: they are rclone's quota, not ours. When `rclone` is missing, the page names the package and does not pretend the account is connected.
20. **Scheduled backups and one-click restore are in the plan.** Phase 15. The manual archive Hearth already takes (`ops::backup`, now `backups::backup`) is the operation the schedule runs. Restore is one confirmation, then a job.
21. **Self-update reads GitHub releases of this repository and ignores pre-releases.** Drafts are ignored too. The tag is compared with `CARGO_PKG_VERSION`. Apply still checks the sha256 published beside the tarball and still refuses to swap the binary when systemd did not start the process.
22. **The container engine is swappable. Docker Engine is the default until Kiri's Linux packages are stable. Kiri is supported as an option now.** Kiri is a Docker Engine API daemon written in Rust ([runkiri.com](https://runkiri.com)). On Linux it is `kiri.service`, and the socket is `/run/kiri/docker.sock`, group `kiri`, mode `0660` ([Kiri on Linux](https://docs.runkiri.com/linux/)). It is beta. The installed unit sets `DOCKER_HOST=unix:///var/run/docker.sock` and keeps `--docker` as the CLI. `--docker-host unix:///run/kiri/docker.sock` selects Kiri. `--docker-fallback-host` defaults to the Docker socket and is used only when the selected engine is Kiri and the compose file needs something Kiri refuses. Those flags are sockets, not a new client.

    "Stable" here means both of the following are true in Kiri's own docs: the Linux packages are no longer marked beta, and the apt and dnf repository the Linux page currently describes as not ready ("will serve") is published. A later change to `install.sh` then makes Kiri the default and Docker the optional engine. That change is a follow-up to phase 13, not a new feature.

    The fallback is Docker Engine only when `docker info` against that socket is dockerd. Kiri's own service links `/var/run/docker.sock` to `/run/kiri/docker.sock` while nothing else owns the path, and removes the link when it stops. If Docker Engine starts, it replaces the link ([Kiri on Linux](https://docs.runkiri.com/linux/), "Where docker finds Kiri"). Treating the link as Docker would send the fallback app back to Kiri.

    What Kiri refuses is taken from the migration guide's "Differences to expect" table and the "Not supported" lists, as published on 17 November 2026, not from a frozen guess:

    - A user network whose driver is `bridge` or omitted, plus `network_mode` of `bridge`, `host`, `none`, `container:…`, or `service:…`, runs on Kiri. IPv6 on a user bridge (`enable_ipv6` / `--ipv6`) is supported in those docs, so it is not a reason to fall back.
    - Any other network driver, including `macvlan`, is refused ("Other drivers are refused"). Hearth warns, then uses Docker Engine when it is installed.
    - A published port whose protocol is not `tcp` or `udp` is refused. Same warning and fallback.
    - A mount of type `bind`, `volume`, or `tmpfs`, and a volume driver `local` or omitted, runs on Kiri.
    - Any other mount type, or a volume driver other than `local`, is refused. Same warning and fallback.
    - GPUs, `--gpus`, and a GPU device reservation are refused with an error. Same warning and fallback.
    - `--device` is listed as supported, and `--privileged` is a security flag Kiri accepts. Neither is a Kiri fallback. Hearth's own `docker run` shorthand still rejects `--privileged` (phase 4), which is Hearth's rule.

    An Engine API call Kiri does not implement returns `Kiri does not support … yet` ([containers](https://docs.runkiri.com/docker/containers/)). The store warning is computed from the compose file before install, so the admin sees it before `compose up`. The table is a snapshot of the beta. When Kiri's docs drop a row, the matching warning is deleted. Hearth does not learn a refusal by trying the create and reading the error, because that would start a half-applied app.

    The `kiri` group is root-equivalent: a member can run containers as root and mount any path ([Kiri on Linux](https://docs.runkiri.com/linux/)). The installer says that when `--with-kiri` is used. The service user joins `docker` by default, and joins `kiri` only when Kiri is installed. `hearthd` itself is not root (decision 23).

    **Linux packages, as the docs stand on 17 November 2026** ([Kiri on Linux](https://docs.runkiri.com/linux/)). Kiri is beta. The install script is `curl -fsSL https://runkiri.com/install.sh | bash`. Its printed example downloads `kiri_0.2.1_amd64.deb`, checks `SHA256SUMS-linux`, and needs systemd. Two packages exist, as `.deb` and `.rpm`, for x86-64 and arm64, and they conflict: `kiri` (engine, plus `docker`, Compose, and buildx) and `kiri-lite` (engine only). The full package's CLI is at `/usr/libexec/kiri/docker` when `/usr/bin/docker` already belongs to someone else. `kiri-lite` has no buildx. The socket is `/run/kiri/docker.sock`, group `kiri`, mode `0660`. The page's 0.1.14 note says installing the package does not start `kiri.service` until `sudo kiri host-access $USER` (or the window). The install script's success text says the service is already running. There is no apt or dnf repository yet, so `apt upgrade` does not see new versions; upgrades re-run the script or install a new package. Signed apt and dnf repositories are described as not ready ("will serve"). x86-64 packages are tested in Kiri's own CI on Ubuntu 24.04 and Fedora 44. `kiri import` is listed under Mac only. That is why Docker Engine is the default until the stable test in this decision is met.

23. **`hearthd` runs as the unprivileged user `hearth`. Privileged work goes through `hearth-priv`.** The helper is phase 7c, and phase 8 does not start without it. `--allow-power` uses the same helper. There is no second privilege path.

    **How it is invoked.** A root systemd socket unit `hearth-priv.socket` listens on `/run/hearth/priv.sock`, group `hearth`, mode `0660`. A connection starts `hearth-priv.service` as root (`Accept=yes`, one request per process). `hearthd` connects and writes one JSON object. The helper writes one JSON result and exits. Polkit is not the execution path: a rule that lets the `hearth` user run `mount` with a caller-supplied argument list is a second parser, and it is easier to get wrong than a typed request. Beacon already decides "may I change the machine?" with `is_root` (`crates/beacond/src/system.rs`). The helper starts with that check and refuses to run if it is not root. `hearthd` never is.

    **Interface.** The request is `{ "op": "<name>", ...fields }`. The executable is not a field. The helper picks the program from a fixed table, resolves it with kit's `find` (PATH, then `/usr/sbin` and `/sbin`), and runs it with an argv the helper built. No shell. The ops are:

    - `mount` and `umount`
    - `write_mount` for a mergerfs pool unit the helper renders itself
    - `samba_conf`, `smbpasswd`, `smbcontrol`
    - `mkfs_ext4`
    - `power` (`reboot` or `poweroff` only)
    - `daemon_reload` and `restart_unit` for units the helper wrote, plus `hearthd.service`
    - `fuse_allow_other`, which appends the exact line `user_allow_other` to `/etc/fuse.conf` when it is missing (dropped in phase 7c; see its "As built")
    - `app_sites`, every app name Hearth wants (`{"name", "port", "https"}` each): the helper renders `/etc/nginx/conf.d/hearth-apps.conf` itself, one `server` per `<name>.<app_domain>` passing to `127.0.0.1:<port>`, checks it with `nginx -t` (putting the old file back if nginx refuses) and runs `systemctl reload nginx.service`. Only with `allow_proxy = true` and a plain DNS name in `app_domain` in `/etc/hearth/helper.conf`; the request never carries a domain, path or config text. Each name is one lowercase DNS label, none twice, at most 500. A file at that path without the helper's first line is never replaced. `hearthd --app-domain` sends it after an app refresh when the list changed, and not again for a list the helper refused

    **How arguments are checked.** The helper re-reads the machine. It does not trust a path the request merely names.

    - A mount source must appear in `lsblk --json` that the helper just ran, as a `/dev/` node. The filesystem type is one of `ext4`, `xfs`, `btrfs`, `vfat`, `exfat`, `ntfs`, `nfs`, `cifs`. The target is canonicalized and must sit under `/mnt/hearth` or under the data root in the root-owned file `/etc/hearth/helper.conf`. Each mount option is one token from a fixed list (`defaults`, `ro`, `rw`, `noexec`, `nosuid`, `nodev`). `..`, a NUL, or a token that starts with `-` is refused.
    - Unmount uses `findmnt`. The target must be one of those prefixes. `/`, the stacks directory, and the data root while a managed app is running are refused.
    - A pool unit is rendered by the helper from the member list and the mount point. The request does not include unit text. The filename is `systemd-escape --path` of that mount point. `sync_units` from kit writes it and deletes Hearth units that request no longer names.
    - Samba: the helper writes only `/etc/samba/hearth.conf`, from a list of shares. Each path must be an existing directory. Each username matches `^[a-z][a-z0-9_-]{0,30}$`. The include line added to `smb.conf`, if absent, is exactly `include = /etc/samba/hearth.conf`. `smbcontrol` is called as `smbcontrol all reload-config` with no further arguments. `smbpasswd -a -s` gets the username as its only argument and the password on stdin. The password is not logged. The socket is not a network port.
    - `mkfs.ext4` runs only when the helper's own `lsblk` shows that partition with no mount point and no children, and the `confirm` field is exactly that device path (decision 13).
    - Power runs `systemctl reboot` or `systemctl poweroff` with no extra arguments, and only when `/etc/hearth/helper.conf` says `allow_power = true`. `hearthd --allow-power` is what makes `hearthd` send the request. Both must be set. The installer writes the file as root, mode `0644`, so the service user cannot flip it.
    - `restart_unit` accepts `hearthd.service` and `rclone@<name>.service` where `<name>` matches the username rule. It does not restart `docker.service` or `kiri.service`.

    A staged change (phase 7b) still lives in `hearthd`: apply asks the helper, and rollback asks it to write the previous unit or Samba file. The helper does not keep the countdown. Tests point `HEARTH_PRIV_SOCKET` at a recording stand-in. Unknown ops and a source of `/etc/passwd` are refused.

## How Hearth maps onto CasaOS today

Status words: **Have**, **Partial**, **Missing**.

Hearth's own "Not built" list (`README.md`) is the start: several servers in one UI, more users and roles, two-factor login, a reverse proxy with HTTPS, scheduled backups and one-click restore, VMs, RAID or ZFS, network shares. Of those, this plan takes up users (without roles), network shares, scheduled backups and one-click restore, and the installer and self-update. Several servers in one UI, roles, two-factor login, a built-in TLS proxy, VMs, and RAID or ZFS stay out, as [Scope](#scope) says.

### App store and install

| Feature | CasaOS | Hearth |
| --- | --- | --- |
| Bundled catalog of compose apps | Official store, published as a zip | **Have.** `catalog/Apps/*/docker-compose.yml`, twelve apps. `crates/hearthd/src/store.rs` |
| CasaOS on-disk layout `Apps/<name>/docker-compose.yml` | `service/appstore.go` `BuildCatalog` walks that tree and accepts `.yaml` as a fallback | **Have.** `store::entries` reads `Apps/` and `apps::compose_file` accepts `compose.yaml`, `compose.yml`, `docker-compose.yml`, `docker-compose.yaml`. It reads `category-list.json` and `recommend-list.json`, and a v2 `dist/` (`store.json`, `apps/<id>/` with `meta.json`) wins over `Apps/` when both exist (`sources::store_root`, `store::is_v2`). It does not read `featured-apps.json` |
| Third-party store sources | `POST /appstore` with a zip URL. The sample config registers the official `store/main.zip` and `bigbeartechworld/big-bear-casaos` (`app-management.conf.sample`). `UpdateCatalog` downloads the zip and finds the `Apps/` directory inside | **Missing.** `--catalog DIR` is one local folder (`crates/hearthd/src/main.rs`) |
| Categories, recommendations, author filter, architecture filter | `GET /categories`, `GET /apps` filters, `category-list.json`, `recommend-list.json`. `ComposeAppStoreInfoList` drops apps whose `architectures` omit the host | **Partial.** Category is a free string on the app. Filters are client-side in `crates/web/src/lib.rs` (`sync_filters`). No architecture filter, no recommended row, no per-store grouping |
| `x-casaos` title, tagline, description, icon, category, `port_map` | Top-level block. See the field matrix below | **Have** for those fields. `apps::Meta::parse`. Icon must be `http://` or `https://` |
| `x-casaos` `id`, `main`, `index`, `scheme`, `architectures`, `version`, `tips`, screenshots, author, developer | Spec in `docs/specs/compose-and-x-casaos.md`. Runtime identity in `BuildCatalog` is the compose `name`, not the folder | **Missing.** Hearth's id is the lowercased folder name (`store::entry_id`). `port_map` wins over the container's published ports (`apps::assemble`), and the Open link is always `http://<host>:<port>` with no `index` and no `scheme` (`crates/web/src/app.rs`, `crates/web/src/tiles.rs`) |
| One-click install | `POST` install compose (`openapi.yaml` `installComposeApp`) | **Have.** `ClientMsg::Install` takes an id from any store, writes the confirmed text unchanged to `<stacks>/<id>/compose.yaml`, and runs `docker compose up -d --wait`. Before that, `preflight::check` creates missing bind sources inside the stack folder or an existing `--data-root` (default `/DATA` when it exists), refuses any other missing bind source by name, refuses Docker's socket on Kiri, and refuses a published port that is taken. A folder `hearth` may not create (a parent a container owns) is created by root in a `busybox:1.36` container on the app's engine and given to the data folder's owner, as a job before `compose up` (`asroot.rs`) |
| Edit before install, edit after | CasaOS apply-settings (`applyComposeAppSettings`) | **Have** for managed apps. The store page shows the YAML; `SaveCompose` writes it and runs `compose up -d --remove-orphans` |
| Custom compose, not from a store | UI import. v1 also exports compose (`ToComposeYAML`) | **Have.** Store page, Custom install: paste a compose file, see it, install it (`ClientMsg::PreviewCustom`, `InstallCustom`). The phase 3 checks apply |
| Custom install from `docker run` or a legacy app file | UI parses `docker run` (`CasaOS-UI` v0.4.17, `AppSection.vue`). `POST /convert?type=appfile` turns a legacy app file into compose (`route/v2/convert.go`) | **Partial.** A pasted `docker run` line with `--name`, `-p`, `-v`, `-e`, `--restart` becomes a compose file shown before install (`crates/hearthd/src/runline.rs`); `--privileged`, host network and other flags are refused by name. Legacy app files are not converted |
| Install progress and failure that keeps the file | Changelog 0.4.1; Hearth already keeps the file on failure | **Have.** Jobs stream command output (`crates/kit/src/jobs.rs`, `crates/web/src/jobs.rs`). A failed install leaves the compose file so it can be fixed |
| Start, stop, restart | `setComposeAppStatus` | **Have.** `SetApp`, `Restart` |
| Uninstall, with or without data | `uninstallComposeApp`. Data lives in the binds, often `/DATA/AppData/$AppID` | **Have.** `Remove` runs `compose down`. With `delete_data` it deletes the stack folder and the app's own folder under `--data-root` (`/DATA/AppData/$AppID`, `preflight::app_data`), never a shared folder such as `/DATA/Media` and never the root. What the plain delete cannot remove (files a container wrote as another user) is deleted in a `busybox:1.36` container on the app's engine; the records go only once the delete worked or the compose file is gone |
| Update from the store | `updateComposeApp` replaces the running app with the store's compose. `upgradableAppList` compares tags. `:latest` also checks the registry digest (`common/constants.go` `NeedCheckDigestTags`) | **Have.** `CheckUpdates` also compares each managed app's store file with the file Hearth installed (`ops::note_store_updates`, the `installed` table). `Update` writes the store's new file the way an edit is saved, then `compose pull` and `compose up -d`; it replaces only a file that is still the store's own as installed, never an admin's edit made at install or since. An app installed before this records the store's file as its baseline only while the two match. Registry digests (`docker buildx imagetools`) still cover `:latest`, and a CLI without buildx is reported by name |
| Health check after install | `checkComposeAppHealthByID` | **Have.** Install runs `compose up --detach --wait` (Compose 2.1.1 or newer), so a container that turns unhealthy or stops fails the job with compose's reason. A one-shot service that exits on purpose can also fail it on some Compose releases; the file is kept, so it can be fixed and started |
| Clone an installed app | Changelog 0.4.1 | **Have.** App page, Clone: the app's compose file is offered under a new name in the editor, then installed like a custom install (`ClientMsg::CloneApp`). Ports and `container_name` are left for the admin to change; a taken port is refused by the phase 3 check |
| Logs, per container | `composeAppLogs`; UI log view | **Have.** `Watch` streams logs (`crates/hearthd/src/ws.rs`) |
| Container terminal | v1 `DockerTerminal` | **Have**, off unless `--allow-terminal` (`crates/hearthd/src/term.rs`) |
| Host shell | v1 `/sys/wsssh` and `/sys/ssh-login` | **Have**, same flag, same opt-in warning in the README |
| Environment secrets masked | not a CasaOS claim; Hearth does it | **Have.** `crates/hearthd/src/docker.rs` |
| Ports, mounts, networks on the app page | container inspect | **Have.** `AppDetail` in `crates/proto/src/lib.rs`, `crates/web/src/app.rs` |
| Port already in use | OpenAPI schema `ComposeAppValidationErrorsPortsInUse` | **Missing.** Compose's own error comes back as job output, with no check beforehand |
| CPU and memory per app | v1 `AppUsageList` | **Have.** `docker stats` polling (`crates/hearthd/src/docker.rs`) |
| Pinned apps on the home grid | CasaOS app grid | **Have.** Pins in SQLite (`crates/hearthd/src/db.rs`) |
| Unmanaged containers still listed | CasaOS shows containers it did not install | **Have.** `apps::assemble` lists every Compose project and lone container. Only stacks under `--stacks` are `managed` |
| Backup of an app's folder | v1 `ArchiveContainer` | **Have** (phase 15). `Backup` tars the stack folder, and the app's own folder under the data root, while the app is stopped, by hand or on a daily or weekly schedule, and Restore puts an archive back from the app page (`backups.rs`) |
| Service-level `x-casaos` ports, volumes, env descriptions | Present on current store files (the Syncthing fixture). The v2 spec says the build strips them | **Missing**, on purpose. The admin edits the compose text. See decision 4 |

### Container engine

CasaOS assumes Docker. Hearth today does too: `--docker` defaults to `docker` (`crates/hearthd/src/main.rs`) and every call is that binary (`crates/hearthd/src/docker.rs`). Decision 22 changes the default engine, not the client.

| Feature | CasaOS | Hearth |
| --- | --- | --- |
| Run Compose apps | Docker, required by `casaos.sh` | **Partial.** The CLI is already configurable. The engine is whatever that CLI's default context is. There is no Kiri default, no per-app engine, and no warning when a compose file asks for a GPU, a macvlan, or a mount type other than bind, volume, or tmpfs |
| Talk to a chosen socket | CasaOS uses the local Docker daemon | **Missing.** `DOCKER_HOST` is not set by `hearthd`. `--docker PATH` is the whole switch |
| Install the engine | `get.docker.com` from `casaos.sh` | **Missing.** Phase 13 installs Docker Engine by default and Kiri only with `--with-kiri` (decision 22) |

### Files

The file browser is off unless `hearthd --files DIR` (`crates/hearthd/src/files.rs`). Every path is confined to that directory. CasaOS browses the whole machine as root.

| Feature | CasaOS | Hearth |
| --- | --- | --- |
| List, download, upload, mkdir, rename, delete | `route/v1.go` groups `/folder`, `/file`, `/batch` | **Have**, inside the root. Upload limit is 2 GiB (`MAX_UPLOAD` in `crates/hearthd/src/main.rs`). Upload will not overwrite |
| Copy, move, multi-select | `POST /v1/batch/task` | **Have** (phase 7). `Rename` and `Copy` take one `path` or a `paths` list (`crates/hearthd/src/files.rs`). A move across disks falls back to copy-then-delete when `rename` returns `EXDEV` (`crates/hearthd/src/fileops.rs`). A link is moved, copied, or deleted as a link |
| Create and edit a text file | `POST /v1/file`, `GET /v1/file/content`, `PUT /v1/file` | **Have** (phase 7), up to 1 MiB, UTF-8 only |
| Download several files as one archive | `GET /v1/batch` and `route/v2.go` `InitDir` | **Have** (phase 7). Links inside are left out |
| Image preview | `GET /v1/image` | **Have** (phase 7). `/api/files/raw` sends PNG, JPEG, GIF, WebP, AVIF, BMP, and ICO with their image type. SVG stays a download, since it can carry script |
| Folder size | `GET /v1/folder/size` | **Have** (phase 7), on request per folder, 16 levels and 200,000 entries at most |
| Search | `GET /v1/other/search` | **Have.** Ctrl+K jumps to apps and pages (`crates/web/src/palette.rs`). Phase 7 added a file-name search under the folder showing, with the same caps as folder size and 200 results |
| Share a folder on the LAN | Samba, below | **Have** (phase 11) |
| Peer-to-peer send (CasaConnect) | `GET /v1/file/ws`, `GET /v1/file/peers`. Changelog 0.3.0 | **Missing.** This plan uses a signed download link instead of a rendezvous protocol. See phase 7 |
| Share link | Documented for ZimaOS (`ZimaDocs` `source/zimaos/share-via-link.md`). CasaOS's share path is Samba plus CasaConnect | **Have** (phase 7). Decision 17: an unguessable token, an expiry, revocation, read-only unless write is turned on for that link, no login required |
| Cloud drives (Dropbox, Google Drive, OneDrive) | `GET/DELETE /v1/cloud`, `GET /v1/driver`. The wiki checklist names those three. The official installer does not install rclone; the Arch community instructions add it | **Have** (phase 14). The Storage page connects them with the admin's own app; rclone mounts each at `/mnt/hearth/cloud/<name>` and Files opens it as a place of its own |

### Storage

| Feature | CasaOS | Hearth |
| --- | --- | --- |
| Disk usage on the dashboard | `GET /v1/sys/utilization` and the storage list | **Have.** `crates/hearthd/src/host.rs` via `sysinfo`. Filesystems under 1 GiB and pseudo filesystems are hidden |
| SSD / HDD kind | disk list | **Have**, when sysinfo knows |
| SMART health, temperature, power-on hours | Installer pulls in `smartmontools`. Hearth reads `smartctl` | **Have.** `crates/hearthd/src/smart.rs`, every 30 minutes |
| Alerts for a full disk, a failing drive, heat, memory, a crashed app | notify log | **Have.** `crates/hearthd/src/alerts.rs`, pushed through ntfy or a webhook when an address is set (`crates/kit/src/notify.rs`) |
| List block devices that are not mounted | `GET /v1/disks` | **Have** with `--allow-mount` (phase 8): every disk and what is on it, from `lsblk` (`crates/hearthd/src/disks.rs`) |
| Mount and unmount an existing filesystem | `POST/DELETE /v2/local_storage/mount`, `DELETE /v1/disks` | **Have** (phase 8), through `hearth-priv`, undone unless kept within a minute |
| Format, create a storage volume, remove it | `PUT /v1/storage` format, `POST /v1/storage`, `DELETE /v1/storage` | **Partial** (phase 10): format an empty partition as ext4 and mount it. No partitioning, no removing a volume |
| Merge disks with mergerfs ("CasaOS HD" at `/DATA`) | `GET/POST /v2/local_storage/merge`, `POST /merge/init`. OpenAPI `Merge` defaults `fstype` to `fuse.mergerfs`, `mount_point` example `/DATA`, options `defaults,allow_other,category.create=mfs,moveonenospc=true,minfreespace=1M` | **Have** (phase 9): a pool at the data root from disks mounted in `/mnt/hearth`, with those options plus `nosuid,nodev` |
| USB auto-mount | `GET/PUT /v1/usb/usb-auto-mount`. Installer enables `devmon@devmon` and points udevil at `/DATA` (`get` `casaos.sh` `Configuration_Addons`) | **Have** (phase 8): `devmon@hearth` from the udevil package, turned on and off through `hearth-priv` |
| Per-interface network, CPU power | `GetSystemUtilization` | **Partial.** Hearth sums physical NICs and skips `lo`, `docker`, `veth`, `br-`, `virbr`, `tailscale`, `tun`, `tap`, `wg`. No power reading |

### Shares and accounts

| Feature | CasaOS | Hearth |
| --- | --- | --- |
| Samba server, one share per folder | `route/v1/samba.go`, `service/shares.go` writes `/etc/samba/smb.casa.conf` and includes it from `/etc/samba/smb.conf` | **Have** (phase 11). Hearth's own file, `/etc/samba/hearth.conf`, per person with no `force user`; CasaOS's shares import |
| Connect to a remote SMB server | `GET/POST/DELETE /v1/samba/connections` | **Have** (phase 11): a `cifs` mount, its login in a 0600 file |
| NFS | No dedicated route. LocalStorage `POST /mount` takes an `fstype`, so an NFS mount is a generic mount, not a separate screen | **Missing.** Phase 8's mount call is how NFS is attached. There is no NFS server in this plan |
| Accounts | UserService `route/v1.go`: register, login, refresh, list usernames, profile, password, avatar, per-user key/value, delete | **Have** (phase 12): named people, each an admin, Argon2, 30-day sessions per person, five-failure lockout, setup code from another machine; each person's Samba account follows their password. No profiles, avatars or roles |
| Roles, two-factor | not in the UserService routes | **Missing**, and out of scope (decision 9, and the README) |

### Dashboard, settings, notifications

| Feature | CasaOS | Hearth |
| --- | --- | --- |
| Resource widgets | README feature list; utilization API | **Have.** Home tiles, hour/day/week history (`crates/hearthd/src/db.rs`, `crates/web/src/home.rs`) |
| App grid with status | app list | **Have.** `crates/web/src/tiles.rs` |
| Activity list | notify log (`route/v1/notify.go`) | **Have.** `Event` log, kept across restarts |
| Push notifications | in-UI log | **Have**, ntfy or any URL that accepts the ntfy headers. CasaOS does not speak ntfy; this stays |
| External links on the dashboard | `GetSystemEntry` in `route/v1/system.go` | **Deferred.** Pins and Ctrl+K already jump to apps and pages. A free-form link list is not a phase |
| Change the manager's port from the UI | Gateway `PUT /v1/gateway/port`. The v1 handler `PutCasaOSPort` exists but the route is commented out in `route/v1.go` | **Deferred.** Decision 15: the installer picks 80 or 8787. The UI does not change it |
| Restart and shut down the machine | `PUT /v1/sys/state/:state` | **Have**, off unless `--allow-power` |
| Restart the manager | `POST /v1/sys/stop` exits the process and systemd restarts it | **Missing.** Phase 13 asks the helper to restart `hearthd.service` only (decision 23) |
| Search engine and wallpaper settings | Changelog 0.4.1 (startpage.com), UI wallpaper path | **Missing**, on purpose (decision 12) |
| Themes | CasaOS light/dark snapshots | **Have.** Four themes (`README.md`) |
| Command palette | CasaOS search | **Have** for apps and pages |

### Install, service, update

| Feature | CasaOS | Hearth |
| --- | --- | --- |
| Install script | `curl -fsSL https://get.casaos.io \| sudo bash` (`get` `casaos.sh`) | **Have.** `scripts/install.sh` (phase 13) |
| Uninstall script | `casaos-uninstall`, downloaded beside the install | **Have.** `hearth-uninstall` (`scripts/uninstall.sh`); `--purge` deletes `/var/lib/hearth`, never `/DATA` |
| systemd unit, enabled on boot | `casaos.service`, `Type=simple`, `Restart=always`, `User=root`, `WantedBy=multi-user.target` | **Have.** `hearthd.service` (`scripts/hearthd.service`), `User=hearth`, plus `hearth-priv.socket` |
| Architectures | Script maps `x86-64` to `amd64`, `aarch64` to `arm64`, `armv7` to `arm-7`, `riscv64` to `riscv64`. README "Hardware Compatibility" lists amd64, arm64, armv7 | **Have** for amd64 and arm64 (decision 16). armv7 and riscv64 get a sentence, not a download |
| Distros the script accepts | Official: Debian 12, Ubuntu Server 20.04, Raspberry Pi OS (`CasaOS` `README.md`). Script's tested set is `debian`, `ubuntu`, `raspbian`. OpenWrt and Alpine abort. Anything else warns and asks. Community notes name Elementary, Armbian, Arch | **Have.** Debian, Ubuntu and Raspberry Pi OS; OpenWrt aborts; anything else needs `--yes` |
| Dependencies the script installs | `curl`, `smartmontools`, `parted`, `ntfs-3g`, `net-tools`, `whiptail`, `udevil`, `samba`, `cifs-utils`, and Docker from `get.docker.com` if missing. Refuses Docker older than 20. Refuses under 400 MB RAM. Warns under 5 GB free on `/` | **Have.** Docker Engine from `get.docker.com` unless Docker runs, refused under 20; Kiri with `--with-kiri` or `--engine kiri`; `smartmontools`, `samba`, `cifs-utils`, `udevil`, `mergerfs`, `ntfs-3g` |
| Self-update of the manager | `GET /v1/sys/version/check` against `https://api.casaos.io/casaos-api/version`, `POST /v1/sys/update`, or `curl -fsSL https://get.casaos.io/update \| sudo bash` | **Have.** Settings' Hearth panel (`update.rs`): this repo's GitHub releases, pre-releases skipped, sha256 checked, installed through the helper |
| Version command | `casaos -v` | **Have.** `hearthd --version` (`-V`) |

## Catalog compatibility

Two store shapes are in the wild. CasaOS-AppManagement today consumes the first. The AppStore docs describe the second as what new clients should consume. Hearth has to do both before an existing store "just works".

### What the running CasaOS service actually installs

From `service/appstore.go` and `app-management.conf.sample`:

1. A store source is an HTTP(S) URL of a zip, or the built-in `default` directory.
2. The zip is downloaded, extracted, and accepted only if some directory inside is named `Apps` (`StoreRoot`). A GitHub `archive/refs/heads/master.zip` of a store repo qualifies, which is how the Big Bear source is registered.
3. Each app is `Apps/<folder>/docker-compose.yml` (`.yaml` if `.yml` is absent).
4. The catalog key is the compose project `name`, not the folder name (`BuildCatalog` stores `catalog[composeApp.Name]`).
5. `category-list.json` and `recommend-list.json` sit next to `Apps/`.
6. Installed apps are written under `AppsPath`, which the sample sets to `/var/lib/casaos/apps`.
7. Downloaded stores are cached under `AppStorePath` = `/var/lib/casaos/appstore`.

The official sample URL is `https://cdn.jsdelivr.net/gh/IceWhaleTech/CasaOS-AppStore@gh-pages/store/main.zip`. That zip is the v1 artifact. `docs/migration/overview.md` says v1 clients keep using `dist/store/main.zip` while v2 clients use `dist/store.json` and `dist/index.json`.

### What Hearth accepts today

`hearthd --catalog DIR` reads `DIR/Apps/<folder>/` and names the app from the folder (`store::entry_id` in `crates/hearthd/src/store.rs`). A checkout of a v1 store repo works for listing and, for the bundled catalog, for install. A zip URL does not. A v2 `dist/` tree does not: apps live at `dist/apps/<x-casaos.id>/docker-compose.yml` plus `meta.json`, and the folder name is the reverse-domain id.

`catalog/README.md` says the layout and the `x-casaos` block are the CasaOS app store's. That is true for the bundled files and for a v1 checkout. It is not true for a store URL, for `x-casaos.id`, or for the v2 build output.

The bundled files also differ from official apps in a way that matters when the same app is installed from the real store:

- Hearth's Jellyfin and Syncthing bind `./data` next to the compose file (`catalog/Apps/Jellyfin/docker-compose.yml`, `catalog/Apps/Syncthing/docker-compose.yml`).
- The official fixture binds `/DATA/AppData/$AppID/config` and `/DATA` (`CasaOS-AppManagement` `common/fixtures/sample.docker-compose.yaml`), and uses `$PUID`, `$PGID`, `$TZ`.

Hearth already exports those four variables, so the official file's interpolation works. The directories have to exist, and `/DATA` has to be the merged pool. Hearth must not rewrite the file to `./data`, or an admin who later opens it on CasaOS would lose the path.

### `x-casaos` field matrix

"Read" means Hearth uses it today. "Needed" means an official file is wrong or incomplete without it.

| Field | Where it lives after a v2 build | Hearth today | Needed for unchanged install |
| --- | --- | --- | --- |
| `id` | compose and `meta.json` | Ignored. Folder name is the id | Yes, as the stable store key used to check for updates. Install id stays the compose `name` when that name is a legal Compose project name, which is what `BuildCatalog` keys on |
| `main` | compose | Ignored | Yes, to know which service is the UI |
| `index` | compose | Ignored | Yes, appended to the open URL |
| `port_map` | compose | Read, including a bare number or a string | Already used as `App.port` |
| `scheme` | compose | Ignored | Yes, `http` or `https` when opening the app |
| `icon` | compose | Read if `http(s)` | Have |
| `title` | compose, locale object or string | Read, English key | Have |
| `tagline`, `description` | v2 moves them to `meta.json`; v1 leaves them in the compose | Read from the compose | v1 have. v2 needs `meta.json` |
| `category` | `meta.json` in v2; compose in v1 | Read from the compose | Same split. Unknown categories are kept, not rejected. The current official list is Media, Productivity, Home, Networking, AI, Finance, Social, Developer, Others (`category-list.json`). Older files still say `Backup` and `Cloud` |
| `architectures` | `meta.json` in v2 | Ignored | Yes, so an arm64 host does not offer an amd64-only app |
| `version` | `meta.json` | Ignored | Yes, for store updates that are not a registry digest change |
| `tips` | `meta.json` | Ignored | Yes, shown before install |
| `author`, `developer`, `thumbnail`, `screenshot_link`, `website`, `repo`, `support`, `docs`, `release_notes` | `meta.json` | Ignored | Display only. They do not change how the container runs |
| Service-level `x-casaos` (`envs`, `ports`, `volumes`) | stripped by the v2 build; still in v1 files | Ignored | Not required to run the file. Docker Compose ignores `x-*` extensions |
| `store_app_id` | property name in `common/constants.go` | Ignored | Read it when it is present on an installed file, so an adopted CasaOS app still knows which store entry it came from |

`store::check_compose` requires valid YAML and a non-empty `services` map. That stays. It does not run `docker compose config`; phase 0's real-engine check does, for the files the phases install.

### What "install unchanged" requires

1. Register a store by the zip URL CasaOS already stores in `app-management.conf`, or by a local directory that contains `Apps/`.
2. Also accept a v2 root that contains `store.json` and `apps/<id>/docker-compose.yml`, because that is what `docs/quick-start/repository-structure.md` tells store authors to publish. Listing reads `meta.json` for the fields the v2 build removed from the compose file. The compose file that gets installed is still the one in the store, byte for byte.
3. Choose the stack id from the compose `name` when `apps::valid_id` accepts it, and fall back to the folder name. Record `x-casaos.id` beside it for updates.
4. Leave the YAML bytes alone. Before `compose up`, create missing directories only for binds inside an existing `/DATA` or inside the stack folder. Do not create `/DATA` when it is missing. A bind whose source does not exist and is outside those two places fails the install with that path, so Docker is not left to create it. A bind that already exists, including `/var/run/docker.sock`, is kept, because the admin confirmed the file (decision 4). Official store files only bind `/DATA` and `/DATA/AppData/$AppID`.
5. Pass `AppID`, `PUID`, `PGID`, `TZ` as today. `PUID`/`PGID` stay the user who runs `hearthd`, not a hardcoded `1000`. CasaOS defaults `PUID` to `1000` (`common/constants.go`); using the service account is the safer match for a systemd user that is not uid 1000.
6. Drop the "id must already be in the bundled catalog" check. The bundled `catalog/` is just the first source.

## Migration from an existing CasaOS install

The goal is that the containers keep their volumes and their names, and Hearth starts managing the compose files CasaOS already wrote. CasaOS is stopped only after a dry run lists every app Hearth would adopt.

**Leave in place**

- `/var/lib/casaos/apps/<name>/` — the installed compose files (`AppsPath`).
- `/DATA` and `/DATA/AppData/<app>/` — the mergerfs pool and the per-app data the official files bind.
- `/etc/samba/smb.conf` and `/etc/samba/smb.casa.conf` — existing shares keep working as long as `smbd` is left running. Hearth imports the share paths in the Samba phase; it does not rewrite CasaOS's include during the first migrate.
- Docker images and volumes. Nothing runs `docker compose down -v`.
- The mergerfs mount and udevil/devmon, until the storage phases know how to recreate them. Uninstalling CasaOS before that point can remove the unit that mounts `/DATA`. The migration doc tells the admin to leave CasaOS installed and stopped, not uninstalled, until `/DATA` still mounts at boot without it.

**Do not import**

- CasaOS's user database and JWT key. The admin sets a Hearth password. CasaOS's default username `admin` / password `casaos` (`common/constants.go`) is not copied.
- CasaOS's app-store cache under `/var/lib/casaos/appstore`. Hearth re-registers the URLs from `app-management.conf` instead of trusting a half-downloaded zip.
- ZeroTier state. Remote access is the admin's proxy or VPN (decision 10).

**Adopt command**

`hearthd --import-casaos /var/lib/casaos` does the following and prints a report. It does not start containers.

1. Read each `apps/<name>/docker-compose.yml` (and `.yaml`).
2. Take the stack id from the compose `name` when it is a legal id, otherwise from the directory name. Skip a name that collides with a stack Hearth already has, and say so.
3. Copy the compose file to `<stacks>/<id>/compose.yaml` unless `--adopt-in-place` is set, in which case `--stacks` is pointed at `apps/` and the file stays where CasaOS put it. Copy is the default so a failed import does not touch CasaOS's copy.
4. Record `x-casaos.id` as the store id when the file has one. CasaOS's `store_app_id` is the compose project name, so it is the stack id, not the store id.
5. Check that every bind source exists. Missing `/DATA/AppData/...` directories are created. A missing `/DATA` is a hard stop: the pool is not mounted, and inventing an empty directory would hide the data.
6. Print the `docker compose` project name CasaOS used and the id Hearth will use. They must be the same string, or `compose up` creates a second project beside the running one. When they differ, the report says so and the import skips that app until the admin renames one of them.
7. Register each `appstore =` URL from `/etc/casaos/app-management.conf`.

After the admin reviews the report, a second invocation with `--apply` runs `compose up --no-start --no-recreate` for each adopted id. Containers that already exist under that project name are adopted as they are, because Compose sees the same project and the same file: running ones keep running, stopped ones stay stopped, and none is recreated. One app's `compose up` is given five minutes, so a stuck app fails alone instead of stopping the import.

**Settings that move by hand**

- Notification URL, pins, and the activity log are Hearth's. They start empty.
- The file browser root should be `/DATA` once the admin passes `--files /DATA`. It stays off until then.
- Samba shares keep being served by the existing `smbd` until phase 11 imports `smb.casa.conf`. That import is part of phase 11, not of phase 6. It reads the `path` lines and creates Hearth share records. It does not change the on-disk Samba files until the admin saves a share from the UI, and the first save switches the include to Hearth's file in one write.

## Phases

Each phase is one pull request. It lands tests in the same pull request. It does not add a dependency unless the phase says so and says why. It reuses `fake-docker`, the job runner, `apps::Meta`, `ureq`, `serde_yaml_ng`, and `sysinfo` before adding code. A phase that changes `crates/proto` bumps `VERSION` in `crates/proto/src/lib.rs`. A phase that changes `crates/kit` runs `scripts/check-net-server.py` as well as the Hearth checks, because Beacon links the same crate.

Review: the model that opens the implementation pull request is not the model that reviews it.

The checks named below already exist:

```sh
cargo test --workspace --exclude hearth-web --exclude beacon-web
python3 scripts/check-server.py
python3 scripts/check-web.py
```

`check-server.py` drives `hearthd` against `fake-docker`. `check-web.py` drives the page in headless Firefox. New behavior extends those scripts rather than adding a third harness, except `scripts/check-docker.py` in phase 0, which `fake-docker` cannot stand in for.

### Phase 0 — Real engines, before any later phase

**Scope.** Prove the current install, start, stop, logs, update check, backup, and remove against a real engine. No new product behavior. Docker Engine is the default under test. Kiri is the same script a second time, so the option in decision 22 is real. This pull request is the gate: a non-skipped run against dockerd and a non-skipped run with `DOCKER_HOST=unix:///run/kiri/docker.sock` (decision 14). Phases 1, 1b, 2, 2b, and 3 wait for both. A skip is not a pass.

**Files.** `scripts/check-docker.py`. A short note in `README.md` under "Check it". `crates/hearthd/src/docker.rs` `available` reads `{{.Server.APIVersion}}` instead of `{{.Server.Version}}`. Kiri's own version string is `0.x` ([Kiri on Linux](https://docs.runkiri.com/linux/) shows `0.2.1`); the API version is what "Docker is answering" means. The function today only checks that `version --format {{.Server.Version}}` succeeds (`docker.rs`), so the change is which field it asks for, not a new client.

**Contract.** The script takes the engine on the command line (`--docker-host URI`). The phase 0 pull request runs it twice: once for dockerd's socket, once for `unix:///run/kiri/docker.sock`. Each run installs a tiny compose file through the WebSocket, the same `ClientMsg` values `check-server.py` already sends, then checks, against that same socket:

- `docker inspect` fields `parse_inspect` already reads: id, name, image, state, ports, mounts, env, networks (`crates/hearthd/src/docker.rs` `convert`).
- `docker stats` (the `stats` poll).
- `docker logs --follow` ( `follow_logs` ).
- A second app with `network_mode: host`, which Kiri's migration guide lists as supported.

It then reads a log line, stops the app, and removes it. The file is one published TCP port and one bind under a temp directory, plus the host-network app. No GPU, no macvlan, no mount type other than bind. Exit non-zero on failure. Exit non-zero on a skip when `--require` is set, which is how the phase 0 pull request runs it. Everyday CI without the engines may still skip, and that skip does not satisfy the gate.

**Reuse.** The existing client messages, `--docker`, and `DOCKER_HOST`. No new crate. `fake-docker` stays the everyday stand-in.

**Risks.** Kiri is beta. The host-network app must publish nothing that assumes a bridge address. A pull from a registry can fail offline; the update-check assertion allows "registry unreachable" as a recorded skip of that one assertion, and still fails if `compose up` itself fails. The two runs are recorded in the pull request (the command and the pass), not described as "ran somewhere".

**Tests.** `python3 scripts/check-docker.py --require --docker-host unix:///var/run/docker.sock` and the same with `unix:///run/kiri/docker.sock`, both green, on the phase 0 pull request. `check-server.py` stays the everyday check and must still pass.

### Phase 1 — Identity and the `x-casaos` fields install needs

**Scope.** Parse the fields the matrix marks as needed for install and for opening the app. Do not download stores yet.

**Files.** `crates/hearthd/src/apps.rs` (`Meta`), `crates/hearthd/src/store.rs`, `crates/proto/src/lib.rs` (`StoreApp`, `App`), `crates/web/src/store.rs`, `crates/web/src/app.rs`. A fixture copied from `CasaOS-AppManagement` `common/fixtures/sample.docker-compose.yaml` under `crates/hearthd/tests/fixtures/`, trimmed only if the license header requires a pointer back at the CasaOS Apache-2.0 file.

**Contract.** `Meta` gains `store_id`, `main`, `index`, `scheme`, `architectures`, `version`, `tips`. `StoreApp.id` becomes the compose `name` when `valid_id` accepts it, else the folder name. `StoreApp.store_id` is `x-casaos.id` when present. Opening an app uses `scheme`, `port_map`, and `index`. Missing `scheme` stays `http`. An architecture list that excludes the host marks the entry uninstalled-and-unavailable; it does not hide it, so the admin can see why.

**Reuse.** `serde_yaml_ng`, already the parser. Locale selection stays the `english()` helper.

**Risks.** Bundled folder names and compose `name` values already match (`name: jellyfin` in the Jellyfin file). A fixture test locks that. Bumping `VERSION` forces the page and the server to move together; `check-web.py` and `check-server.py` both start a fresh pair, so they catch a skew.

**Tests.** Unit tests in `apps.rs` and `store.rs` on the official-shaped fixture and on the bundled catalog. Extend `check-server.py`'s catalog assertions for `store_id` and the open URL. `check-web.py` opens one app and checks the link.

### Phase 1b — Which engine runs an app

**Scope.** Detect the engine behind the CLI, remember which engine an app uses, and warn in the store before installing a file Kiri cannot run. Routing sends that app at the fallback socket. The compose file is still not rewritten.

**Files.** `crates/hearthd/src/docker.rs` (set `DOCKER_HOST` on the command it already builds), new `crates/hearthd/src/engine.rs` for the compose scan and the info parse, `crates/hearthd/src/db.rs` (column on the app row: `kiri` or `docker`), `crates/hearthd/src/main.rs` (`--docker-host`, `--docker-fallback-host`), `crates/proto/src/lib.rs` (`StoreApp` gains the warning text; `App` gains `engine`), `crates/web/src/store.rs`.

**Contract.** Default `--docker-host` is `unix:///var/run/docker.sock` (decision 22). `--docker-fallback-host` is the same Docker socket, and it is consulted only when `--docker-host` is Kiri. Both go through the one binary from `--docker` (decision 3). `engine.rs` reads a compose file and returns the first matching row of the decision 22 table, or nothing. When the selected engine is Docker, every file installs there, including a GPU file. When the selected engine is Kiri, the store page shows the refusal before install and names Docker as the engine that will run it. If that fallback socket's `docker info` is not Docker Engine, the install button stays disabled. A file with no match installs on the selected engine. The choice is stored with the app. Every later `compose`, `logs`, and `stats` call for that app sets `DOCKER_HOST` to the matching socket. An app is never started on both.

**Reuse.** `serde_yaml_ng` to read the compose file, the same parser `check_compose` uses. `Docker::command` already builds the process; it gains an environment variable. `fake-docker` grows an `info` answer and, when `FAKE_DOCKER_ENGINE=kiri`, an error `Kiri does not support … yet` for a GPU reservation, so the detector tests do not need a real engine.

**Risks.** Kiri's beta list will move. The table cites the doc URLs and the date it was checked, and a refusal is a row in that table, not a string scraped out of a failed `compose up`. `/var/run/docker.sock` may be Kiri's symlink; the fallback is used only after `docker info` says the socket is Docker Engine. Two engines keep separate images, and `kiri import` is documented as Mac-only ([Kiri on Linux](https://docs.runkiri.com/linux/), "Commands on Linux"), so an app sent to Docker is pulled there, not copied. A compose file that bind-mounts `/var/run/docker.sock` is refused on Kiri by phase 3, with the reason, rather than started against whichever engine owns that path. The `kiri` group can mount any host path; the installer states that.

**Tests.** Cargo tests on compose fixtures: a bridge with `enable_ipv6` is allowed, a `macvlan` network warns, a GPU reservation warns, a `tmpfs` mount does not, a volume driver other than `local` warns. `check-server.py` with `FAKE_DOCKER_ENGINE=kiri` installs a plain file on the default socket and refuses a GPU file when the fallback info is not Docker. `check-web.py` opens the store and sees the warning on the GPU fixture. `check-docker.py` gains a second file, the GPU one, and runs it only against the Docker half; the Kiri half must not be asked to create it.

### Phase 2 — Store sources

**Scope.** More than one catalog. A source is either a local directory or an HTTPS URL of a zip that contains `Apps/`. Refresh on a timer and from the store page.

**Files.** New `crates/hearthd/src/sources.rs`. `crates/hearthd/src/store.rs`, `crates/hearthd/src/db.rs`, `crates/hearthd/src/main.rs`, `crates/proto/src/lib.rs`, `crates/web/src/store.rs`. `crates/hearthd/Cargo.toml` gains the `zip` crate.

**Contract.** SQLite table `sources(id, kind, url_or_path, etag, fetched_at)`. `kind` is `dir` or `zip`. The bundled `./catalog` is the first `dir` source and cannot be removed. `POST` is a new `ClientMsg::AddSource { url }` and `RemoveSource { id }`. Listing unions every source. The same compose `name` from two sources is shown once, with both source names, and install uses the first. Download follows redirects, rejects a non-HTTPS URL, caps the zip at 50 MB, and rejects a zip entry whose path escapes the destination. `category-list.json` and `recommend-list.json` are read when present. Recommended apps are flagged, not filtered out.

**Reuse.** `ureq` for the download, the same HTTP stack as `crates/kit/src/notify.rs`. `zip` is new: shelling out to `unzip` is how a hostile store writes outside the cache directory, and Hearth has no safe unzip helper today. Nothing in the workspace reads zip files.

**Risks.** A large store makes the first refresh slow. The job runner already streams long work; refresh is a job. A zip that is a GitHub archive has a top-level folder; `StoreRoot`'s walk ("find a directory named `Apps`") is the rule, reimplemented in `sources.rs` and tested on a zip with a prefix.

**Tests.** Cargo tests cover `StoreRoot`, the size cap, and a path-traversal zip with no network. A local directory source in `check-server.py` asserts the app appears and a second source with the same `name` does not duplicate the row. An HTTPS fixture, if used, trusts a test CA generated in the test. Production code does not special-case loopback HTTP.

v2 `dist/` is phase 2b only if phase 2's zip of a v1 store is not enough to install the official `main.zip`. The official sample URL is a v1 zip, so v2 is the next pull request, not this one.

### Phase 2b — v2 store output

**Scope.** A source whose root contains `store.json` and `apps/<id>/docker-compose.yml`.

**Files.** `crates/hearthd/src/sources.rs`, `store.rs`.

**Contract.** `meta.json` fills the fields the v2 build removed from the compose file (`docs/specs/compose-and-x-casaos.md`, the "moves to meta.json" list). The bytes written to the stack folder are the store's `docker-compose.yml`, not a file Hearth assembled. `store.json`'s `store_id` is the source name.

**Reuse.** The phase 2 source table. Its `kind` stays the transport (folder or zip); v1 or v2 is read from the layout each time, since a source can change layout between refreshes.

**Risks.** A store that publishes both `Apps/` and `dist/` must be detected as v2 when `store.json` exists, so Hearth does not list every app twice.

**Tests.** A fixture tree under `crates/hearthd/tests/fixtures/v2-store/` with one app. Cargo test lists it and returns the compose bytes unchanged.

### Phase 3 — Install an official compose file unchanged

**Scope.** Remove the bundled-catalog gate. Create parents for binds inside the data root. Fail closed when some other bind source does not already exist. Check the published port is free before `compose up`.

**Files.** `crates/hearthd/src/ops.rs` (`install`), `store.rs` (`check_compose` grows a bind check), `crates/hearthd/src/main.rs` only if the data root needs a flag.

**Contract.** `ClientMsg::Install` accepts an id that any source can resolve. New flag `--data-root` defaults to `/DATA` when that directory exists, and to `<data>/DATA` otherwise, so a laptop run without a pool still works. Hearth creates missing parents only inside an existing `--data-root` or inside the stack folder. It does not create `--data-root`. A bind of `/DATA` when `/DATA` is missing is an error, matching the migration rule. Any other bind source that does not already exist is an error naming the path. A source that exists is left as the file wrote it, except a bind of `/var/run/docker.sock` when the app's engine is Kiri: that install fails before `compose up`, and the error says the socket is the engine's root API and on a Kiri host that path is either missing, a symlink to `/run/kiri/docker.sock`, or Docker's own socket ([Kiri on Linux](https://docs.runkiri.com/linux/), "Where docker finds Kiri"). The admin can edit the file or send the app to Docker Engine. A port collision returns a `ServerMsg::Error` before any container is created. `Remove` with `delete_data` also deletes bind sources that sit under `--data-root` (the `/DATA/AppData/$AppID` case) and still never deletes `--data-root` itself. After `compose up`, the job reads the health state `docker inspect` already returns and fails the job when a container stays unhealthy.

**Reuse.** `compose()` already sets the variables. `check_compose` already parses YAML.

**Risks.** Creating directories the admin did not expect. The prefix rule is the mitigation: Hearth creates children of an existing `--data-root` and of the stack folder, and nothing else. A missing path outside those two is reported and not created. An existing socket such as `/var/run/docker.sock` is mounted only when the confirmed file says so.

**Tests.** Extend `check-server.py` with a source whose compose binds `$AppID` under the temp data root, and with a compose that binds a path that does not exist outside that root, which must be refused and not written. A compose that binds `/var/run/docker.sock` is refused when the fake engine is Kiri, and the error names the socket. `check-docker.py` installs the data-root file on Kiri and checks the bind directory was created and the container is running. Phase 0's non-skipped runs are already on record before this phase starts.

### Phase 4 — Custom install

**Scope.** Paste a compose file, or paste a `docker run` command, and install it as a managed stack. This is the CasaOS "custom install" path. Clone copies one managed app's compose file to a new id and installs that copy, which is the changelog 0.4.1 action. The clone does not copy container state off the engine; it copies the file and runs `compose up` on the same engine.

**Files.** `crates/hearthd/src/runline.rs` (new, the `docker run` parser), `ops.rs`, `crates/proto/src/lib.rs` (`ClientMsg::InstallCustom`), `crates/web/src/store.rs`.

**Contract.** `InstallCustom { name, text }` where `text` is either a compose file or a single `docker run` line. The parser accepts `docker run` with `--name`, `-p`/`--publish`, `-v`/`--volume`, `-e`/`--env`, `--restart`, and the image. It rejects `--privileged` and the host network, with the reason. A volume whose source does not exist is held to the phase 3 rule: created only inside the data root or the stack folder, refused otherwise. The result is a compose file the admin sees before confirm, then the phase 3 install path. The stack id comes from `--name` or from the image name, passed through `valid_id`.

**Reuse.** Phase 3's installer. No Docker CLI parser crate: the accepted flag set is small, and a general parser would accept flags this phase is refusing.

**Why this is written here.** Nothing in the workspace turns a `docker run` string into compose. CasaOS does the conversion in the Vue app (`AppSection.vue`), which Hearth cannot call.

**Risks.** A command with shell quoting. The parser handles single and double quotes and refuses a line it cannot tokenize, rather than guessing.

**Tests.** Table tests in `runline.rs` for the official-shaped cases (port, volume, env, restart) and for `--privileged`. `check-server.py` installs a pasted compose and a `docker run` line through `fake-docker`. `check-web.py` opens the custom-install sheet, pastes a compose file, and sees the preview.

### Phase 5 — Updates that follow the store

**Scope.** An installed app with a `store_id` is updatable when the store's compose `version`, image tag, or file hash differs from the installed file. `:latest` keeps today's registry digest check.

**Files.** `crates/hearthd/src/ops.rs`, `docker.rs` only if the digest helper needs a tag split, `crates/proto/src/lib.rs` (`App.update` stays a bool; the event text says whether the store file or the registry changed).

**Contract.** `Update` for a store app writes the store's compose file the same way `SaveCompose` writes an edit, then `compose pull` and `compose up -d`. A digest-only update does not replace the compose file. `UpdateAll` does both kinds. `remote_digest` today runs `docker buildx imagetools inspect` (`crates/hearthd/src/docker.rs`). The full `kiri` package ships buildx; `kiri-lite` does not ([Kiri on Linux](https://docs.runkiri.com/linux/)). The installer requires the full package, so buildx is on the CLI Hearth calls. A missing buildx plugin is an error that names it, not a silent "no update". No second registry client.

**Reuse.** `SaveCompose` and `check_updates`.

**Risks.** Replacing a compose file the admin edited. If the installed file's hash differs from the hash recorded at install, the update stops and the error tells the admin to open the file. Hearth does not merge YAML.

**Tests.** `check-server.py` with two copies of a tiny store, the second changing the image tag. `fake-docker` already tracks outdated images; the store-file case does not need it. `check-docker.py` updates the tiny file's tag against a local image on Kiri, so it does not depend on Docker Hub. A test with `buildx` removed from `PATH` asserts the error names the plugin.

### Phase 6 — Adopt a CasaOS app directory

**Scope.** The migration command in [Migration](#migration-from-an-existing-casaos-install). No UI yet beyond a report on stdout. The UI can come after the command has been run against a fixture.

**Files.** `crates/hearthd/src/adopt.rs`, `main.rs` (`--import-casaos`, `--apply`, `--adopt-in-place`).

**Contract.** As the migration section. CasaOS's `store_app_id` is the compose project name, so it maps to the stack `id`, not to `store_id`. `store_id` stays `x-casaos.id`. Exit code 0 when the report is clean, 1 when any app was skipped. Adoption talks to the engine that already has the containers. A CasaOS install is dockerd, so `--import-casaos` uses the Docker Engine socket, not Kiri, unless the admin passes the socket those containers are actually on. Container ids and Compose project names do not exist on the other engine. Moving an adopted app onto Kiri is a separate command, not this one: it pulls the images there, runs `compose up` on Kiri, and leaves the dockerd project stopped. It is not implied by import. The report also stats `/DATA/AppData/<id>` and says when its uid is not the uid of `--data` (decision 5). It does not `chown`. CasaOS files are often owned by uid 1000 (`common/constants.go` `DefaultPUID`), which may not be the owner of Hearth's data directory.

**Reuse.** `Meta::parse`, `valid_id`, phase 3's bind check.

**Risks.** Adopting a running project's files and then changing them. `--apply` is a separate invocation so a dry run cannot start containers. The command refuses to run when `--demo` is set.

**Tests.** A fixture tree shaped like `/var/lib/casaos/apps` plus an `app-management.conf`. Cargo test runs the dry run, including an AppData directory owned by a different uid, which is reported and not chowned. `check-docker.py` adopts a stack that is already `compose up`'d on dockerd under the same project name and checks Hearth lists it as managed without recreating the container (the container id stays the same). The same id is absent on Kiri. An adopted file that asks for macvlan stays on dockerd.

### Phase 7 — File manager gaps

**Scope.** Extend the file actions that already exist. `Action::Rename` moves inside the root via `std::fs::rename` (`crates/hearthd/src/files.rs`). This phase adds copy, a copy-then-delete fallback when `rename` fails with `EXDEV`, and the same operations on a list of paths. It also writes a text file, downloads a selection as a zip, shows an image, reports one folder's size, searches file names, and creates a share link. Still confined to `--files`. There is no parallel Move action.

**Files.** `crates/hearthd/src/files.rs`, `crates/web/src/files.rs`, `crates/hearthd/src/db.rs` for share tokens.

**Contract.** `Action::Rename` stays the move. It falls back to copy-then-delete on `EXDEV`. `Action` gains `Copy`, with the same shape as `Rename`: one `path` and the new path in `to`, or a `paths` list and a folder in `to` that each goes into under its own name, so one request covers a multi-select. `Delete` takes `path` or `paths`. `GET/PUT /api/files/text?path=` reads and writes a file under 1 MiB. `GET /api/files/raw` for an image sets an image content type. `GET /api/files/size?path=` gives one folder's size, with a depth cap, and `GET /api/files/search?q=&path=` returns names under that folder, same cap. `POST /api/files/archive` with a list of paths returns a zip built with the `zip` crate. It is a form post whose `paths` field holds a JSON list, so the browser saves the zip as it arrives. `POST /api/files/share` returns a URL whose token is 32 random bytes. The row stores the SHA-256 from `sha2`, the same crate `crates/kit/src/auth.rs` uses (phase 7 exported `hash_token`, and `new_token` beside it, rather than hashing a second way). The row also stores the path, the expiry, and a write flag that defaults to false (decision 17). Expiry defaults to 1 day and cannot be set past 7. `DELETE` on the share revokes it. `GET /s/<token>` looks up the hash and, when the write flag is false, allows only download of that file or a zip of that folder. Upload, rename, and delete on a read-only link get 403. No session cookie is required. `files::resolve` runs again at request time.

**Reuse.** `files::resolve` for every path. The session code's "store the hash, not the token" pattern in `crates/kit/src/auth.rs`. `zip` from phase 2.

**Risks.** A token is a capability. The UI shows the expiry, the read-only state, and a revoke button. Tokens are not created for a path outside the root, because `resolve` runs before insert. CasaConnect's peer rendezvous is not built; a link is the share this phase delivers.

**Tests.** `check-server.py` copies, moves, writes, zips, searches a name, creates a link, downloads it without a cookie, checks that a POST to a read-only link is refused, checks that revoke makes the same URL 404, and checks a `../` path inside the archive request is refused. A move across disks needs two file systems, which `check-server.py` cannot make without root, so a unit test in `crates/hearthd/src/fileops.rs` feeds the move a rename that fails with `EXDEV`. `check-web.py` creates a folder, edits a text file, ticks a name, searches, and makes, uses, and revokes a share link.

### Phase 7b — Host helpers move into kit

**Scope.** Disks, shares, cloud mounts, and self-update call the same process and file helpers Beacon already has, and mount, pool, and Samba changes use the same apply-then-confirm-then-roll-back shape. This phase only moves code. Behavior of Beacon stays the same.

**Files.** New modules under `crates/kit` (names follow what is there: a `host` module and a `stage` module). `crates/beacond/src/system.rs` and `crates/beacond/src/stage.rs` call them. Hearth does not gain features in this phase.

**Contract.** What moves, verified in the current files:

- `find` searches `PATH`, then `/usr/sbin` and `/sbin` (`system.rs`).
- `output` runs a program and returns stdout, or stderr when the status is not success.
- `is_root` is true when `/proc/self` is uid 0.
- `write` writes a file and sets mode `0o640` when the file is a secret, otherwise `0o644`.
- `sync_units` writes a list of unit files into a directory and deletes files with Beacon's prefix that the new list does not name. The prefix stays Beacon's argument; Hearth will pass its own.
- `TOOLS` stays in `beacond`. It is Beacon's list (`networkctl`, `nft`, `dnsmasq`, `hostapd`, `iw`, `wg`, `tc`). The lookup uses `find`.
- `stage.rs` applies a draft, and on failure applies the previous settings again (`apply` puts the earlier config back when `system.apply` fails). A kept change waits out a countdown (`confirm_time`, default 60 seconds) unless someone presses Keep; otherwise the previous settings are applied again.

Hearth's mount, pool, and Samba edits use that confirm window. A file rename does not. `hearthd` is not root (decision 23). The calls that need root go through phase 7c, which uses `find`, `output`, `write`, and `sync_units` from this phase, and refuses to start unless `is_root` is true.

**Reuse.** The functions above. They are private in `beacond` today, which is why Hearth cannot call them yet.

**Risks.** A kit change that breaks Beacon. This phase runs `check-net-server.py`, `check-net-rules.py`, and `check-net-web.py`.

**Tests.** Beacon's existing tests, plus a kit unit test that `find` sees a program under `/usr/sbin` and that a failed apply restores the previous text. No new Hearth behavior.

### Phase 7c — The privileged helper

**Scope.** Decision 23. `hearth-priv`, the socket, and the allow-list. No disk UI yet. Phase 8 is the first caller.

**Files.** New crate `crates/hearth-priv` (the root binary only, depending on `hearth-kit`). `scripts/hearth-priv.socket` and `scripts/hearth-priv.service`. `crates/hearthd` gains a client that speaks the JSON request. Workspace `Cargo.toml` members list.

**Contract.** As decision 23. The helper links kit and does not link the web server. `hearthd` runs as `hearth` and has no `CAP_SYS_ADMIN`.

**Reuse.** Kit `find`, `output`, `is_root`, `write`, and `sync_units` from phase 7b. No polkit rule and no new crate beyond this binary.

**Risks.** A request field that becomes an argument. The tests refuse a device path of `/etc/passwd`, an option of `suid`, and an unknown `op`. A password must not appear in the helper's log. The socket mode `0660` and group `hearth` are checked by the unit test that reads the socket unit file.

**Tests.** Cargo tests of the validator with no privileges. `check-server.py` points `HEARTH_PRIV_SOCKET` at a stand-in that records one JSON request and rejects a second op. Beacon's checks stay green because kit's behavior did not change.

**As built.** `crates/hearth-priv` checks every op of decision 23 (`src/check.rs`) and runs them (`src/main.rs`); `hearthd`'s client is `crates/hearthd/src/privileged.rs`, and power is its first caller. Three details differ from the text above. With `Accept=yes` systemd needs a template unit, so the service is `scripts/hearth-priv@.service`. Pool units are told apart by their first line (`# Written by hearth-priv.`) rather than a file-name prefix, because a pool at the data root (`/DATA`) escapes to `DATA.mount`, so the helper deletes its own marked `.mount` units that a `write_mount` no longer names instead of calling kit's `sync_units`. The helper refuses to unmount the data root and the stacks folder at all; whether apps are running is `hearthd`'s check (phase 8), since only it knows its apps. The helper trusts `/etc/hearth/helper.conf` only when it and every folder above it are root-owned and writable by nobody else. A security review of the helper led to these rules on top of decision 23:

- Every folder above a path the helper mounts at, unmounts, pools, or shares must be root-owned, not a link, and writable by nobody else. Otherwise `hearth` could swap a checked folder for a link before it is used.
- Mounts always get `nosuid,nodev`, so a disk or a server cannot carry a setuid root program. A local source must be an unmounted partition, LUKS volume, or LVM volume.
- `mkfs_ext4` refuses a partition that lsblk shows with any signature, including a file system, LUKS, RAID, LVM, or swap.
- Samba shares must sit under `/mnt/hearth` or the data root and name at least one user, unless the share is open to guests (`guest ok = yes`, which then names nobody). Their users, and `smbpasswd`, must be accounts in the `hearth-share` group with uid 1000 and up. The admin decides who is in the group. Each share is written with `invalid users = root`, `guest ok` from the share (default no), `follow symlinks = no`, and `wide links = no`. The share names `homes`, `printers`, `print$`, and `ipc$` are refused.
- A pool unit never replaces a `.mount` unit someone else wrote, in any folder systemd reads. It never goes where something else is already mounted. Pools are mounted `nosuid,nodev` too, since a FUSE mount does not inherit those from its branches.
- Pool members, and anything under a path being mounted, must be on a local file system. On NFS, CIFS, or FUSE, a server elsewhere decides what a folder's owner and mode mean.
- The service unit uses no `ProtectHome`, `PrivateTmp`, or `ProtectSystem`. Each of those gives the helper its own mount namespace, and its mounts would then never reach the machine.
- The lock is `/run/hearth-priv.lock`, mode `0600`, outside the folder `hearth` can enter, and a request waits at most a minute for it. The helper exits as soon as it has replied, so a client that sent nothing does not keep it alive.
- One request runs at a time, under a lock. Files are written through a temporary file and a rename (kit's `write`).
- A client has 10 seconds to send its request. A program has 2 minutes, except `mkfs.ext4`, which has 25.
- `fuse_allow_other` is dropped. Root runs mergerfs and does not need `user_allow_other`, while adding it would let any user, `hearth` included, make `allow_other` FUSE mounts.

### Phase 8 — Disks, mount, USB

**Scope.** List free disks. Mount and unmount a filesystem that already has a type. Toggle USB auto-mount. No formatting and no mergerfs yet. Mount and unmount go through phase 7c. `hearthd` does not run `mount`. `--allow-power` is the same helper's `power` op, still off unless the unit and `/etc/hearth/helper.conf` both allow it.

**Files.** New `crates/hearthd/src/disks.rs`. `crates/hearthd/src/host.rs` keeps the usage numbers. `crates/proto/src/lib.rs` gains `BlockDev`. `crates/web/src/lib.rs` storage section. `main.rs` flags `--allow-mount`.

**Contract.** `--allow-mount` is off by default, same pattern as `--allow-power`. When on, `hearthd` may run `findmnt --json` and `lsblk --json` itself (those are reads). `mount` and `umount` are helper ops. Mount sources must be a `/dev/` node `lsblk` reported. Mount points must be empty directories under `/mnt/hearth` or the existing `/DATA` children. The helper checks that again. USB auto-mount shells out to `udevil` and `devmon` through the helper, because that is what CasaOS's installer configures, and the helper writes a systemd drop-in only to enable `devmon@hearth`. When `udevil` is absent the toggle returns a clear error naming the package, and does not grow a udev daemon.

**Reuse.** `sysinfo` for the live usage tiles. `findmnt` and `lsblk` are util-linux, already on the distros CasaOS supports. Privileged calls go through `hearth-priv`, which uses kit's `find` and `output` (phase 7b). A mount or unmount is a staged change: apply, confirm, or roll back, the same shape as `crates/beacond/src/stage.rs`. No new crate.

**Why not a Rust mount library.** The kernel mount API needs `CAP_SYS_ADMIN` and a careful flag set. The `mount` binary is what the host's fstab and CasaOS already use (`CasaOS-LocalStorage` talks about mount records; the installer uses udevil). Hearth stays a caller.

**Risks.** Unmounting `/` or `/DATA` while apps are running. The unmount call refuses the mount point `/`, the stacks directory, and `--data-root` while any managed app is running. A PATH shim in tests replaces `lsblk`, `findmnt`, `mount`, and `umount` so `check-server.py` never touches the developer's disks.

**Tests.** Unit tests parse recorded `lsblk --json` and `findmnt --json` fixtures. `check-server.py` runs with the shim and checks a fake USB disk appears and that unmount of `/` is refused. `check-docker.py` is unchanged. A note in the phase PR says a real USB stick is a manual check, not CI.

**As built.** `crates/hearthd/src/disks.rs` reads `lsblk --json --bytes --paths` (falling back to `MOUNTPOINT` for util-linux before 2.37) and `findmnt --json --list`, and asks the helper for `mount`, `umount` and a new op, `usb_automount`. The storage page lists each disk with what is on it, a Mount button for a free file system and an Unmount button for mounts under `/mnt/hearth` or the data root, and a USB auto-mount switch. Details beyond the text above:

- A mount or unmount waits for Keep (kit's `Staged`, `HEARTH_CONFIRM_SECS`, default 60). Not kept, it is undone: an unmount mounts the same source again, a mount is unmounted. One change waits at a time; another is refused until it is kept or undone. Undoing remounts with the default options. An unmount is refused unless an undo could mount it back: the folder must be in `/mnt/hearth` or directly in the data root, the type one Hearth mounts (`nfs4` counts as `nfs`), and not a subvolume or bind mount (`/dev/sda1[/home]` in findmnt). The wait lives in `hearthd`'s memory: if `hearthd` restarts during it, the change stays as it is, neither kept nor undone. If an undo fails (say, something was written into the folder meanwhile), the change keeps waiting and the page says why.
- The helper refuses a mount point that is not empty, and under the data root takes only a folder directly inside it that already exists. A whole disk with a file system and no partitions (some USB sticks) is mountable. A local source is mounted only as the type lsblk sees on it. The helper refuses to unmount anything that holds the stacks folder or the data root, not just those folders themselves.
- Where Hearth mounts and what it mounts is one rule in kit (`crates/kit/src/places.rs`) that `hearthd` and the helper both use.
- `hearthd` refuses to unmount `/`, and refuses to unmount the stacks folder, the data root, anything holding them or anything inside them while any app is running, managed or not, since a container Hearth did not install can still bind a folder there.
- USB auto-mount is `systemctl enable --now devmon@hearth.service` (or `disable`). `systemctl enable` makes the link systemd needs, so no drop-in is written. Its state is read from that link; when the udevil package's `devmon@.service` is missing, the page says to install udevil and the helper refuses with the same reason.
- A real USB stick and a real `mount` are manual checks: CI and `check-server.py` use `lsblk` and `findmnt` shims and a helper stand-in.

### Phase 9 — Mergerfs pool

**Scope.** Combine mounted filesystems into one directory at `--data-root` (default `/DATA`) using the `mergerfs` binary and the options from the LocalStorage OpenAPI `Mount` example.

**Files.** `crates/hearthd/src/disks.rs`, the storage section of `crates/web/src/lib.rs`.

**Contract.** `ClientMsg::SetPool { members: Vec<String> }`. Members are mount points phase 8 already mounted. The helper renders the mount unit (decision 23). Its name comes from `systemd-escape --path` on `--data-root` (so `/DATA` becomes `DATA.mount`, not a hand-built `mnt-hearth-pool.mount`). It also writes `RequiresMountsFor=<data-root>` drop-ins for the engine unit in use (`kiri.service` or `docker.service`) and for `hearthd.service`, so neither starts its containers until the pool is mounted. Removing a member is refused while any compose file under the stacks directory binds a path on the pool; the error names the apps. Creating or shrinking the pool is a staged change (phase 7b): confirm, or the previous unit text is written back.

**Reuse.** systemd, which phase 13 also uses for `hearthd` itself. `systemd-escape` is from the same systemd. The `mergerfs` package is a host dependency phase 13's installer pulls in, not a crate. Unit files are written with kit's `write` and `sync_units`.

**Risks.** A pool that hides the member disks. The UI keeps listing the members. Creating the pool does not move files; the first create on a non-empty `/DATA` is refused unless the directory is already a mergerfs mount (the migration case).

**Tests.** A shim `mergerfs` and a shim `systemctl` record the arguments. Cargo test checks the option string matches the OpenAPI example. No CI machine formats or mounts a real pool.

**As built.** The storage page's Pool row opens a chooser of the disks mounted in `/mnt/hearth`, and saving sends `SetPool`. `hearthd` reads the current members back from the helper's unit (`What=`), and the unit's text is rendered and parsed in one place (`crates/kit/src/places.rs`). Details beyond the text above:

- The helper's `write_mount` does the whole change, in this order:
  1. It writes or removes the engines' drop-ins and reloads systemd, so stopping a pool never stops an engine with it.
  2. It disables pools it no longer names, with `--now`. It disables member units without `--now`, so those disks stay mounted.
  3. It takes over another pool, if there is one.
  4. It writes the units and reloads systemd again.
  5. It enables each member unit, and enables and restarts each pool.

  Restarting a pool restarts the engines that require it. No app is running at that point.
- Members must be local disks mounted at their folder. Each gets a mount unit by file-system UUID, so it comes back at boot. The pool unit has `RequiresMountsFor=` on its members, so it never joins empty folders on the system disk. A member cannot be unmounted, by `hearthd` or the helper, while it is in a pool.
- The point must be empty, or already Hearth's own pool. A mergerfs mount someone else made there, such as CasaOS's `/DATA`, is unmounted and taken over: that is the migration case. The new members must include every branch the old pool joined, read from findmnt's source. When that source is not a list of paths, the takeover is refused. A takeover is kept at once: Hearth cannot rebuild the pool it replaced. Anything else mounted at the point is refused.
- `RequiresMountsFor=` drop-ins (`hearth-pool.conf`) go to `docker.service` and `kiri.service` only, not `hearthd.service`. If the pool fails to mount, `hearthd` must still start, so the admin can fix it from the page. A drop-in of that name that someone else wrote is never replaced.
- `hearthd` refuses any pool change while an app runs, since the pool is remounted. A member leaving the pool is refused while a managed app has a bind source under the data root that exists on that member's disk; the error names the apps.
- When a pool change fails partway, the previous pool is written back at once. The helper's error reply lists the steps it finished, so a refusal, which changed nothing, is left alone. A change that works waits for Keep, like a mount, and goes back to the previous members if nobody keeps it. An app whose compose file cannot be read counts as keeping files on every member.

### Phase 10 — Format a partition

**Scope.** One operation: format a single empty partition and then mount it through phase 8.

**Files.** `disks.rs`, storage UI.

**Contract.** The admin types the device node, which must match a partition `lsblk` shows with no mount point and no children. The helper op is `mkfs_ext4` (decision 23). NTFS and exfat stay "mount what is already there" via the packages the installer added (`ntfs-3g`), not formats Hearth creates. `hearthd` does not run `mkfs`.

**Reuse.** `mkfs.ext4` from e2fsprogs, which Debian and Ubuntu already install.

**Risks.** This is the destructive phase. The typed-name check is the mitigation, covered by a test that a mismatched confirmation does nothing. The shim `mkfs.ext4` records the call and the real binary is not on the test PATH.

**Tests.** `check-server.py` with the shim. No real format in CI, ever.

**As built.** A data partition with nothing on it gets a Format button. That means no file system or signature in lsblk, no mount, no partitions, and a type of Linux data or Microsoft basic data (GPT), or `0x83`, `0x07`, `0x0b` or `0x0c` (MBR). A BIOS boot, EFI system or Microsoft reserved partition looks empty but is never formatted. The helper checks the type too, and runs `mkfs.ext4` without `-F` on an empty input. That way mkfs looks at the device itself and declines to write over any signature lsblk had not seen yet. Then it runs `udevadm settle`, so the mount that follows sees the new file system. The folder to mount at is checked before the disk is touched. The sheet asks for the device path typed out, and offers a folder to mount it at afterwards. `ClientMsg::Format { device, confirm, target }` is checked first by `hearthd`, against its own lsblk and the typed path, and then by the helper's `mkfs_ext4`, against its own lsblk and the typed path again. A mismatch changes nothing and never reaches the helper. Formatting runs as a job (kit's new `Jobs::run_future`), so the page stays live for the minutes it can take, and only one format runs at a time. Afterwards the mount goes through phase 8 and waits for Keep. Formatting itself has no undo. `check-server.py` uses the helper stand-in, so no test ever runs `mkfs.ext4`.

### Phase 11 — Samba and remote shares

**Scope.** Share a folder over SMB. Connect to a remote SMB share. NFS is a phase 8 mount with `fstype=nfs`, not a second screen.

**Files.** New `crates/hearthd/src/shares.rs`. `files.rs` only to add a "share" action that calls it. Web files page and a short storage/shares section.

**Contract.** Shares are rows in SQLite. Saving regenerates `/etc/samba/hearth.conf` and ensures `smb.conf` has `include = /etc/samba/hearth.conf`. The generated stanza sets `path`, `read only` from the share, `guest ok` from the share (default no), and `valid users` to the Hearth usernames granted that share. It does not set `force user`. Saving a share asks the helper to set each granted user's Samba password with `smbpasswd -a -s`, password on stdin (decisions 18 and 23). `hearthd` does not run `smbpasswd`. The only password Hearth can send is one the person just typed: the Argon2 hash cannot be reversed, so the first save asks the admin to type their password again when no Samba account exists yet. Phase 12 calls this same function when a user is created or a password changes, so the two phases do not grow two password paths. Reloading is `smbcontrol all reload-config`. A remote share is `mount -t cifs` with credentials in a file under the Hearth data directory, mode `0600`, not in the compose file and not in the SQLite row (the row stores the path of the credentials file). Writing the include and reloading are a staged change.

**Reuse.** The system's Samba. Hearth does not embed an SMB server. Fruit options from CasaOS's `InitSambaConfig` (`min protocol = SMB2`, the `fruit:` lines) are written once into a `[global]` snippet if the admin turns on "Mac clients", because they are part of the CasaOS-generated config, not a new protocol.

**Risks.** Replacing a distro's `smb.conf`. Hearth only adds an include line, and refuses to start if `smb.conf` is not writable, telling the admin the line to add. Importing CasaOS shares is this phase: read `path =` lines from `/etc/samba/smb.casa.conf` (`CasaOS` `service/shares.go` writes that file), insert share rows, and stop. The include file changes only when the admin saves. A password on the command line would show up in `ps`; the test below checks stdin and an empty argument list.

**Tests.** Unit test the generated stanza against a golden string that includes `valid users = alice` and excludes `force user`. `check-server.py` with `smbcontrol`, `mount`, and `smbpasswd` shimmed: the shim records the password on stdin and not in argv, and a non-zero exit leaves the share unsaved. When `smbd` is actually installed, `check-samba.py` creates a share and reads it back with `smbclient`; otherwise it skips with a sentence.

**As built.** `crates/hearthd/src/shares.rs` keeps the shares as rows, and a Shares panel on the storage page lists them, with a share sheet that Files also opens from a folder's share sheet ("Share on the network instead"). Details beyond the text above:

- Until phase 12, the people a share can name are the accounts in the `hearth-share` group, the same rule the helper applies (now one function in kit's `places`). Hearth records whose Samba password it has set; for anyone else the sheet asks for one. `shares::set_samba_password` is the one path to `smbpasswd`, for phase 12 to call.
- Passwords are set first, so a failed `smbpasswd` leaves the share unsaved. Then the include file and the reload are a staged change in the same wait as a mount or a pool (`disks.rs` `Touched` gained `samba`), so one storage change waits at a time and the Keep banner now sits at the top of the page. Undo writes the previous file and puts the rows back: the rows always hold what Samba was last given. Undo does not undo a password.
- A reload that fails (Samba not running) is reported and the change stands; Samba reads the file when it starts. A `smb.conf` that cannot take the include line fails the save, with the line to add by hand in the message.
- A guest share is `guest ok = yes` and names nobody, since a `valid users` list would shut the guests out; the file then gets `map to guest = bad user` in a `[global]` section before the shares. "Mac clients" adds the fruit options there too.
- An imported CasaOS share names nobody and is not served until the admin picks people or opens it to guests. Shares outside `/mnt/hearth` and the data root are left out, and the message names them.
- A remote share's password goes from the credentials file into the helper request and then into mount.cifs's environment (`PASSWD`), never its arguments. The user name goes in the options, and `uid`/`gid` make the files the data owner's. Connect and Disconnect are staged like any mount, and undoing a disconnect logs in again from the file. A share that does not connect is not remembered, and neither is its login.
- Every share is checked again before Samba is given the list, so one that broke since (folder gone, person out of the group) is named and blocks the change until it is fixed or removed. A remote share whose login file cannot be read is refused rather than tried as a guest, and Hearth does not disconnect a `cifs` mount it has no login for, since it could not connect it again.
- The test that `smbpasswd` gets the password on stdin and not in argv, and mount.cifs gets it in `PASSWD`, runs the helper's own runner against recording shims (`hearth-priv` unit test `a_password_goes_to_stdin_or_the_environment_never_argv`). `check-server.py` uses the helper stand-in, and checks what `hearthd` sends and that a failed `smbpasswd` leaves the share unsaved.
- `check-samba.py` runs against real Samba as root with `--yes`: password, share, people-only and guest access, and read-only, checked with `smbclient`. It also mounts the share with `cifs` where the kernel has it.

### Phase 12 — Accounts

**Scope.** More than one person can log in. Each is an admin. No roles, no per-app ACLs.

**Files.** `crates/kit/src/auth.rs` (hash and check a password given a hash, so the one-global-hash Beacon path stays). `crates/hearthd/src/db.rs` table `users`. `crates/web/src/settings.rs`.

**Contract.** The first password becomes the first user, as today's first-run flow. A name matches `^[a-z][a-z0-9_-]{0,30}$`, which Samba and a Unix account both accept. Settings can add a user with a name and a password of at least 8 characters, and can remove a user who is not the last one. On create, change, and delete, Hearth calls the Samba helper from phase 11 (decision 18): `useradd --system --shell /usr/sbin/nologin` if the Unix account is missing, `passwd -l` so the account cannot SSH, then `smbpasswd -a -s` with the password on stdin. Delete runs `smbpasswd -x` and `userdel`. If `smbpasswd` fails, the Hearth password is put back to the previous hash and the UI says the two were not changed. The service account that runs `hearthd` is not a share login.

Sessions stay the table kit already queries. The `sessions` rows are created by each app's migrations, not by kit running SQL: Hearth's first entry in `crates/hearthd/src/db.rs` `MIGRATIONS` is a literal that includes `sessions (token_hash, expires)`, and the comment says that literal has shipped and must not be edited. Beacon's `crates/beacond/src/db.rs` `MIGRATIONS` starts with `hearth_kit::base_schema!()`, which is the same two columns. Kit's `add_session` inserts `(token_hash, expires)` and `session_is_live` selects those columns (`crates/kit/src/db.rs`). Phase 12 appends a new Hearth migration that creates `users`. If a session must name its user, that migration adds a nullable column; it does not rewrite `base_schema!` or kit's statements. Beacon's database never runs Hearth's new migration, so Beacon's schema stays as it is and `check-net-server.py` still logs in.

**Reuse.** Argon2 and the lockout in `auth.rs`. Beacon's routes keep calling the single-hash helpers, so Beacon's behavior does not change. `smbpasswd` is the Samba tool already assumed by phase 11. No second password store.

**Risks.** A kit change that breaks Beacon's login. The phase runs `check-net-server.py` and `check-net-web.py`. A password in argv would show up in `ps`; the contract forbids that, and the test reads the shim's recorded stdin against an empty argv. An existing Hearth password cannot be pushed to Samba until that person sets it again, because only the Argon2 hash is on disk. The UI says so once, on the settings page, after this phase.

**Tests.** `check-server.py`: second user logs in, wrong password locks, the last user cannot be deleted, and the `smbpasswd` shim records the password on stdin and not in argv. A shim that exits non-zero leaves the old Hearth hash in place. Existing first-run assertions stay.

**As built.** Kit's login takes an app's `Accounts` (`crates/kit/src/auth.rs`): Beacon keeps `OneHash`, the single password in the settings table, so its login does not change; Hearth's is `crates/hearthd/src/accounts.rs`, a `users` table with a name and hash each. Kit gained `hash_password` and `verify_hash`. Details beyond the text above:

- The first run names the first person `admin` unless another name is typed, and a Hearth that had one password moves it into `admin` with its sessions. With one person, logging in needs only the password, so existing scripts keep working; with two, it needs the name. An unknown name costs the same Argon2 time as a wrong password.
- The new migration adds a nullable `user` column to `sessions`. Changing a password logs out that person's other devices, not everyone's. Removing a person deletes their sessions, and an open page loses its socket before it is sent anything more or runs another command, since the socket checks its session on each message either way. A session is given to its person in one statement that requires the person to exist, so a removal during a login leaves no session behind, and a session whose person is gone is not live. Sessions that belong to nobody (from before names) are given to the only person at start, or are not live once there are two. A password change only updates a person who still exists, so it cannot bring back someone removed meanwhile. The old single password moves into `admin` in one transaction.
- Samba accounts follow Hearth's only with `--allow-mount` and Samba installed, the same switch as shares. Otherwise a password change touches nothing else.
- The helper's `add_person` uses plain `useradd`, not `--system`: a system uid is below 1000, and the helper never touches those (decision 23's rule for Samba accounts). The account gets no home, `/usr/sbin/nologin`, the `hearth-share` group, `Hearth account` as its comment, and `passwd -l`. An existing account outside the group is never taken over. Hearth counts an account as its own only when it has that comment, `/nonexistent` as home and `nologin` as shell, since a person can change their own comment with `chfn` but not their home. `remove_person` touches only such an account: it runs `smbpasswd -x` when Samba has the person, then `userdel`. Anyone else's account, and its Samba password, stay. When an add fails at `smbpasswd`, an account made by that add is removed again. Names are lowercased by the page before they are sent. Beacon, which has no names, keeps "That password is not right." Setup answers 400 rather than 500 when the store refuses, since that is mostly a name Hearth does not take.
- A person a share still names cannot be removed until the share stops naming them.
- First run, adding a person and changing a password all put the Hearth side back if Samba refuses. `check-samba.py` makes and removes a real account through the helper.

### Phase 13 — Installer, systemd, uninstall, self-update

**Scope.** The packaging half of "runs on an existing Linux".

**Files.** `scripts/install.sh`, `scripts/uninstall.sh`, `scripts/hearthd.service`, `crates/hearthd/src/update.rs`, settings UI, `README.md` "Build and run".

**Contract.**

- `install.sh` checks it is Linux, maps architecture the way `casaos.sh` `Check_Arch` does, and continues without a prompt on Debian, Ubuntu, and Raspberry Pi OS. Other distros print the warning and continue only with `--yes`. OpenWrt aborts. Release tarballs exist for amd64 and arm64 only (decision 16). armv7 and riscv64 get an exit message, not a download. Kiri's Linux packages are the same two architectures ([Kiri on Linux](https://docs.runkiri.com/linux/)).
- The engine it installs by default is Docker Engine, from `get.docker.com`, unless `docker.service` is already running. It accepts the engine when `docker version --format '{{.Server.APIVersion}}'` succeeds, and it still refuses a Docker Engine whose server version is older than 20. `--with-kiri` also installs Kiri from `https://runkiri.com/install.sh` and does not apply that "older than 20" check to Kiri's `0.x` server version (decision 22). Without `--with-kiri`, Kiri is left untouched. When Kiri's docs meet the stable test in decision 22, a follow-up edits this default and leaves the flags able to select either engine.
- It creates system user `hearth`, in group `docker`, home `/var/lib/hearth`. With `--with-kiri` it also adds `hearth` to the `kiri` group and prints that the group can run containers as root. This account runs `hearthd`. It does not run `hearth-priv`. Share logins are the human users from phase 12, not this account. The script installs `hearth-priv` (phase 7c) as the root socket service and writes `/etc/hearth/helper.conf` with `allow_power = false` and `allow_mount = false`.
- It installs the release tarball's `hearthd` to `/usr/local/bin/hearthd` and the web assets to `/usr/local/share/hearth/web`.
- The `hearthd` unit is `Type=simple`, `User=hearth`, `Group=hearth`, `Restart=always`. Supplementary group is `docker` by default and `kiri` as well when `--with-kiri` was used. `After=` and `Wants=` name `docker.service` by default, or `kiri.service` when that is the selected engine, not both; it is not `Requires=`, so `hearthd` keeps running while the engine is stopped. `ExecStart` binds `0.0.0.0:80` when that port is free, and `0.0.0.0:8787` otherwise (decision 15), with `--data /var/lib/hearth --web /usr/local/share/hearth/web` and `--docker-host unix:///var/run/docker.sock` unless Kiri was selected. `--docker-fallback-host` is set only when both engines are installed. Terminal, files, power, and mount stay off. Turning on power or mount is an edit of both the `hearthd` flags and `/etc/hearth/helper.conf`, which the script prints. Hearth's own calls set `DOCKER_HOST`, so they do not follow whoever currently owns `/var/run/docker.sock`. `hearth-priv.socket` is enabled alongside.
- The installer accepts an engine the way `docker.rs` `available` will: `docker version --format '{{.Server.APIVersion}}'` succeeds. It does not compare `Server.Version` to 20. Kiri reports a `0.x` server version (`0.2.1` in the current install-script example) and would fail that comparison. A Docker Engine whose API version is missing still fails `available`.
- Packages pulled in now: `smartmontools`. `samba`, `cifs-utils`, `udevil`, `mergerfs`, and `ntfs-3g` are installed when the matching phase has landed; until then the script does not install them.
- `uninstall.sh` disables and stops the unit, removes the binary, the unit, and the web assets, and leaves `/var/lib/hearth` and `/DATA` in place. `--purge` deletes `/var/lib/hearth` and refuses to delete `/DATA`.
- Self-update: `GET` the GitHub releases API for this repository. Skip any release with `prerelease` or `draft` set (decision 21). Compare the newest remaining tag with `CARGO_PKG_VERSION`, and show "update ready" in Settings. Apply downloads the tarball for the running architecture (amd64 or arm64), checks a sha256 published next to it, swaps the binary and web assets into place, and restarts the unit. Apply is refused when the process was not started by systemd, because there is no unit to restart and a swapped binary would not be the one running.

**Reuse.** The release tarball is the same artifact `cargo build --release` plus `scripts/build-web.sh` already produce. No new updater framework.

**Risks.** A bad download replacing a good binary. The swap is write-to-temp, checksum, `rename` over the binary, and the previous binary is kept as `hearthd.prev` so the unit can be pointed back by hand. A checksum mismatch deletes the temp file and does not restart.

**Tests.** `install.sh --print-unit` prints the unit and the architecture and does not touch the system; a cargo-free shell test diffs it against `scripts/hearthd.service`. The printed unit has `User=hearth`, `After=docker.service`, and `--docker-host unix:///var/run/docker.sock`. `install.sh --print-unit --with-kiri` adds the Kiri socket as the fallback host and does not make Kiri `After=`. A Kiri-shaped `docker version` fixture whose `Server.Version` is `0.2.1` and whose `Server.APIVersion` is present is accepted by `available`, and a Docker fixture whose server version is `19` is refused by the installer. A second invocation with port 80 reported busy prints `8787`. `check-server.py` points self-update at a local fake release server that serves one pre-release and one stable release, feeds a bad checksum and a good one, and asserts the pre-release is ignored and only the good stable checksum reports ready to apply. The checksum is verified with `sha2`, the crate kit already uses. The test does not exec the restart. `check-docker.py` is unchanged.

**As built.**

- `install.sh` takes the unit from `scripts/hearthd.service` (in the repository or the release folder) and changes only the port, the engine lines and the groups, so `--print-unit` on a machine with port 80 free is that file exactly. `--engine kiri` selects Kiri: `After=` and `Wants=` name `kiri.service`, the socket is Kiri's, and `--docker-fallback-host` names Docker's socket when Docker is installed. `--with-kiri` alone installs Kiri and adds the `kiri` group, but sets no fallback: hearthd uses the fallback only when the main engine is Kiri, so a Kiri fallback under Docker would do nothing. The unit adds `--catalog /usr/local/share/hearth/catalog` (the default is relative to the working folder), `AmbientCapabilities=CAP_NET_BIND_SERVICE` so `hearth` can bind port 80, and `RestartSec=3`.
- Running the installer again updates Hearth and keeps `/etc/systemd/system/hearthd.service` as it is: its port (hearthd holds 80 by then, so a fresh probe would move it to 8787, against decision 15), its engine and any `--allow-*` flags the admin added. Only a missing unit is written, and the script checks that every line it means to change did change. It runs from a `main` function, so a download cut short runs nothing, and the programs it starts read no input from the pipe. A Docker that is installed but stopped is started, not installed again. The docker CLI is required, since Hearth drives every engine through it. `/etc/hearth/installer-made-user` records that the installer made the `hearth` account, so `--purge` deletes only an account it made, and `--purge` also refuses when the helper's `data_root` is inside `/var/lib/hearth`. Uninstalling leaves the shares, pools, people's accounts and Samba settings Hearth made.
- `--check` runs the system, architecture and engine checks and changes nothing; `scripts/check-install.sh` drives it and `--print-unit` with stand-ins for `uname`, `/etc/os-release`, port 80 and `docker`. The tests also ran install.sh and uninstall.sh for real, as root, with `systemctl`, `apt-get` and `docker` stood in: the `hearth` user and its groups, the files and modes, the unit with port 8787, `--purge` refusing when `/var/lib/hearth` is `/DATA`.
- `helper.conf` gains `allow_mount` (disks, mounts, pools, shares, Samba accounts, USB auto-mount) and `allow_update`. The installer writes `allow_power = false`, `allow_mount = false`, `allow_update = true`.
- The release is `hearth-linux-<arch>.tar.gz` with `.sha256` beside it, built by `scripts/release.sh`: a `hearth/` folder with hearthd, hearth-priv, `web/`, `catalog/`, the units and both scripts. The installer downloads `releases/latest/download/`.
- Self-update checks once a day when systemd runs hearthd (`INVOCATION_ID`), and from Settings at any time. A check downloads the newest stable release above this version, keeps it in `<data>/update/hearth.tar.gz` only when its sha256 matches, and says ready. The checksum is fetched first, and a release already kept with that checksum is not downloaded again. Apply needs systemd and the installer's layout (`/usr/local/bin/hearthd`, data in `/var/lib/hearth`, kit's `places`), hashes the kept file again against the published sha256 (the folder is `hearth`'s), and asks the helper's new `update_hearth`. Once that succeeds, the kept file is deleted and the page no longer offers the update, so a second click cannot install it again over the `.prev` copies. hearthd runs as `hearth` and cannot write `/usr/local/bin`, so the helper does the swap. It opens the tarball with `O_NOFOLLOW | O_NONBLOCK` (a FIFO cannot hold its lock) and checks it is the same plain file as the path, copies it into `/var/lib/hearth-priv/update` (root only, on disk rather than in `/run`'s memory), and unpacks it there with GNU tar, which it requires, since GNU tar refuses to write through a link it unpacked. It then checks that hearthd, `web` (with `index.html`) and `catalog` are all there, of the right kind and holding only plain files and folders, before replacing anything. Each old copy is kept as `.prev`; the copy is made beside its target, then two renames swap them. The unpacked copy is removed, also when a step fails, and the unit restarts without waiting so the reply arrives first. The unpacked size is not capped: a release is up to 256 MB packed, and `hearth` can already run root containers through the `docker` group, so a crafted one gains nothing. The helper itself is not replaced by self-update, since that would let the `hearth` account choose root's code: running install.sh again updates it. `allow_update = false` turns self-update off.
- The real helper ran `update_hearth` here as root against a tarball of debug builds: every step but the restart (this container has no systemd). A release holding a link was refused before anything was replaced, and a FIFO in place of the tarball was refused at once. `scripts/release.sh` refuses `web` or `catalog` holding a link.
- Pages now ask for what they show without the "Not connected" toast when the socket is not open yet; the page asks again on Hello.

### Phase 14 — Cloud drives

**Scope.** Connect Dropbox, Google Drive, and OneDrive from a Hearth screen, then mount the remote into the file browser. CasaOS exposes this as list and unmount (`GET/DELETE /v1/cloud`, `GET /v1/driver`).

**Files.** New `crates/hearthd/src/cloud.rs`. `crates/web/src/files.rs` and a connect sheet. `crates/hearthd/src/db.rs` for the remote row (name, provider, mount point). The installer package list gains `rclone` once this phase exists.

**Contract.** Decision 19. The connect sheet is a Hearth page per provider. `hearthd` redirects the browser to the provider's authorize URL and receives the code at `/api/cloud/<provider>/callback`. The token exchange is `ureq` against that provider's token URL. The refresh token is passed to `rclone config create <name> <type> token <json>` with `--config` pointed at `<data>/rclone.conf`, created mode `0600`. The client id and secret the admin pasted live in that same file, not in SQLite and not in the repo. SQLite remembers the remote name, the provider, and the mount point `/mnt/hearth/cloud/<name>`. Mount and unmount are `rclone mount` and `fusermount -u`, supervised by a system template unit `rclone@.service` (one instance per remote, `systemctl start rclone@name`). It is not a systemd user service: the mount has to outlive a login and be visible to the file browser's root. `rclone mount` needs `user_allow_other` in `/etc/fuse.conf` so a process that is not the mounting user can read the mount. The helper's `fuse_allow_other` op appends that exact line when it is missing (decision 23). `hearthd` does not write `/etc/fuse.conf`. Starting `rclone@name` is `restart_unit` on the helper. The file browser shows the mount as a root it can switch to. The authorize URL asks for the read/write scope rclone documents for that backend, because the mount is the admin's own drive. When `rclone` is absent the sheet says which package to install and does not start the redirect.

**How rclone fits.** rclone already speaks all three storage APIs, refreshes tokens, and mounts them as a directory. Hearth's new code is the screen, the OAuth redirect, and the config-file handoff. A Dropbox, Google, or Microsoft crate would duplicate the protocol rclone mounts with, and would leave a second token store beside `rclone.conf`.

**Reuse.** `ureq`, already chosen for store downloads. `rclone` on the host. No new crate.

**Risks.** A token in a log line or in the WebSocket. The callback handler writes the token only into the rclone config and does not emit it. The OAuth `state` parameter is a random value stored in the session, checked on return, so another site cannot finish the redirect. A FUSE mount that outlives a crashed `hearthd` is `rclone@.service`. Without `user_allow_other`, the file browser sees an empty directory; the phase checks the mount as the Hearth user after starting the unit.

**Tests.** `check-server.py` uses a shim `rclone` that records `config create` and `mount` arguments, and a local HTTP stub that plays the token endpoint. The test walks the redirect, asserts the token JSON landed in the config path and not in the SQLite row, and asserts the file mode is `0600`. A real Dropbox login is a manual check. `check-web.py` opens the connect sheet and sees the three providers.

**As built.**

- No `rclone config create`, and no shared `rclone.conf`: each drive has its own `<data>/rclone/<name>.conf` (folder `0700`, file created `0600`), holding its `[name]` section (`type`, `client_id`, `client_secret`, `token`, and for OneDrive `drive_id` and `drive_type`). One file per drive means connecting or removing one never rewrites another's, two sign-ins finishing together cannot lose one, and the rclone mounting a drive, which writes its refreshed token back, only writes its own file. The file is created with `O_EXCL`, so a second drive of the same name fails. Passing the token as an argument would put it in `ps` for every user on the machine, and `config create` on OneDrive would ask which drive interactively. The token JSON has the shape rclone keeps (`access_token`, `token_type`, `refresh_token`, `expiry`), so rclone refreshes it from there.
- OneDrive's drive id comes from Microsoft Graph's `/me/drive` with the new access token, which is what rclone's own config wizard asks.
- The `state` is not kept in the session: the session cookie is `SameSite=Strict`, so the provider's redirect arrives without it. hearthd keeps each `state` (random, from kit's `new_token`) in memory for 10 minutes beside what it needs to finish, and takes it out on first use. A state that is unknown, used, stale, or for another provider does nothing and says nothing, since anyone can reach the address. The callback always redirects to `/#storage`, and for a real sign-in an event says how it went.
- Cloud drives need `--allow-mount` (and `allow_mount` in `helper.conf`), like the rest of the Storage page. The helper's ops are `fuse_allow_other` and `cloud_mount` (`systemctl enable --now` or `disable --now` of `rclone@<name>.service`), not `restart_unit`, and `restart_unit` does not accept rclone units, so a drive comes back after a reboot and an unmount stays unmounted.
- `rclone@.service` runs `rclone mount` as `hearth` with `--allow-other` and `--vfs-cache-mode writes`, the cache in `/var/lib/hearth/rclone-cache`. Its `ExecStartPre=+` makes the mount folder as root, owned by `hearth`, after a `fusermount3 -uz` that clears a mount left by an rclone that died; `ExecStopPost` unmounts the same way. Like the data root, the mount is readable and writable by other users and containers, which is what lets apps and Samba use it. The installer adds `rclone` and `fuse3`; the uninstaller stops every `rclone@` unit first.
- Files takes `?place=cloud/<name>` on every request, and opens it only while `/proc/self/mounts` lists the folder, so an unmounted drive's empty folder on the system disk is never written to. Share links stay in the shared folder.
- The connect sheet shows the return address to register with the provider, `<page origin>/api/cloud/<provider>/callback`, and the browser goes to the provider's authorize address the server answers with.
- `check-server.py` plays the token address and Graph with a local server, rclone with a shim and the helper with a stand-in. It checks the file and folder modes, that the token and secret are in the drive's own config and nowhere in the database, that used and forged states do nothing and say nothing, OneDrive's drive id, Files refusing an unmounted or unknown drive and opening a mounted one (a tmpfs, when the test runs as root), removal, and the message when rclone is missing. A Playwright run drove the sheet: three providers, the return address following the provider, and a sign-in through a stand-in provider page. A real provider login is a manual check.

### Phase 15 — Scheduled backups and one-click restore

**Scope.** Decision 20. A managed app can be backed up on a schedule, and an archive can be restored from the app page in one confirmation. This is the README item "scheduled backups and one-click restore". CasaOS's routes only expose an archive action, which today's `Backup` already matches; the schedule and the restore button are Hearth's.

**Files.** `crates/hearthd/src/ops.rs` (`backup`, `prune_backups`), `crates/hearthd/src/db.rs` for the schedule row, `crates/hearthd/src/main.rs` for the due-check loop, `crates/proto/src/lib.rs` (`ClientMsg::SetBackupSchedule`, `ClientMsg::Restore`), `crates/web/src/app.rs`.

**Contract.** Each managed app has a schedule of `off`, `daily`, or `weekly`, stored in SQLite, default `off`. The existing one-second loops gain a check: when an app is due, Hearth runs the same stop, `tar`, start sequence as `Backup`, then `prune_backups` keeps the newest 7 archives for that app. Restore is `Restore { id, file }`. The file must be a name in the backups directory for that app; a path with a slash or `..` is refused. The UI asks once. The job stops the app, renames the stack folder to `<id>.before-restore`, extracts the archive into the stack folder, and runs `compose up -d`. If `up` fails, the job moves `<id>.before-restore` back and says so. On success it deletes the aside folder. The clock is `hearth_kit::now`, so a test inserts a due row without waiting a day.

**Reuse.** `ops::backup`, `prune_backups`, the job runner, and `tar`. No cron daemon and no new crate. The schedule loop is another task next to `update_loop` and `smart_loop` in `main.rs`.

**Risks.** A restore over a stack the admin edited after the archive was taken. The confirmation names the archive's time and the app. The aside folder is the rollback. A schedule that stops an app every night is visible on the app page, and the default is off, so installing Hearth does not start stopping apps.

**Tests.** `check-server.py` sets a schedule, marks it due, checks a new archive appears and an eighth archive is pruned, then restores an older archive and checks the compose file matches that archive. A `..` archive name is refused and the stack folder is unchanged. `check-docker.py` restores the tiny app on Kiri and checks the same container name comes back running. `check-web.py` opens the app page, sees the schedule control, and confirms a restore.

**As built.**

- The backup code moved from `ops.rs` into `crates/hearthd/src/backups.rs`. Seven archives are kept per app (it was five). An archive belongs to an app only when its name is exactly `<id>-<YYYYMMDD-HHMMSS>.tar.gz`, so pruning `app` no longer deletes `app-two`'s archives, and Restore accepts only such a name.
- `backup_schedules` holds `(app, every, last)`. Choosing daily or weekly counts from that moment, so switching it on does not stop the app at once; choosing the same one again changes nothing. `last` moves when a scheduled backup starts, so a failed one is tried again a period later, not every minute. The schedule is looked at once a minute by `backup_loop` in `main.rs` (`HEARTH_BACKUP_CHECK_SECS` shortens it for tests). An app busy with another job, or whose folder is away during a restore, is tried on the next look. Removing an app forgets its schedule; its archives stay.
- `ClientMsg::Backups { id }` answers with `ServerMsg::Backups { id, every, files }`, newest first. A backup, a restore or a schedule change sends it to every open page. The app page has a Backups panel with the schedule and a Restore button per archive. The confirmation names the app and the archive's time.
- An app whose file binds its own folder under the data root (`preflight::app_data`, the test removing with data uses) has that folder in a second archive, `<id>-<stamp>.data.tar.gz`. It is written first and both are renamed into place when whole, so a listed archive is complete. Both are 0600 and are pruned together, and the size shown counts both. Named volumes and other bind folders are not archived; the notice and the event name them. Only containers that were up are started again.
- Restore swaps every folder the backup holds, the stack folder first and `AppData/<id>` second, each the way the next point says, and puts all of them back if a later step fails. A backup without a data archive leaves `AppData/<id>` as it is, and the notice says so.
- A scheduled backup that fails, or is refused for over an hour after it was due, is a warning alert (`backup:<id>`) until one works, the schedule is switched off or the app is removed. It is kept in the `meta` table over a restart.
- Restore is one job. It stops the app's running containers, then lists the archive and refuses one holding anything but `<id>/`. It unpacks into `<stacks>/.restore-<id>`, checks that `<id>` there is a real folder and not a link, renames `<id>` to `<id>.before-restore`, moves the unpacked folder in, and runs `compose up --detach --remove-orphans`, so the app runs afterwards even if it was stopped (the confirmation says so). On success the aside folder is deleted; when files its containers own stop that, it is renamed to `<id>.before-restore-<stamp>` and an event says where it is, so the next restore is not refused. On any failure what the failed `up` started is stopped, the restored folder is deleted (the archive still has it), the aside folder is moved back, and the app is started again from it if it was running. A `<id>.before-restore` left over is refused rather than overwritten.
- Files an app's containers wrote as another user (root, postgres) are handled as root in a throwaway container on the app's own engine (`asroot.rs`: `docker run --rm --network none --volume ... busybox:1.36`), not by `hearth-priv`: engine access is already root, and the helper never works in folders `hearth` can change. The plain way is always tried first, so a server where it works needs neither the image nor the network. A backup whose host `tar` fails is taken again in the container from the start (stacks read-only), and the archive is given to hearthd's user. A restore lists the archive with numeric owners first; when any entry is not hearthd's own uid and gid it unpacks in the container with `--numeric-owner`, keeping owners and modes, and otherwise unpacks as `hearth` as before. A move of the unpacked folder that `hearth` is refused (another parent needs write permission on the folder itself), and any delete of the unpacked, restored or aside folder that stops part way, is finished in the container. The checks above hold on both paths. When the image cannot be pulled, the job says so and that it is needed once.
- `check-server.py` covers the schedule, a due backup being taken on its own, pruning to 7 while another app's archive stays, a restore, refused names (`..`, another app's, missing), an archive holding another folder, and a restore whose app does not start. With a file and folder made unreadable by chmod and fake-docker's `run` acting as root in a user namespace, it also covers a backup and restore done as root, keeping modes, and a restore whose image cannot be pulled. `check-docker.py` restores the probe app and checks that the same container name comes back running from the archived file. It needs a real engine, so it did not run here. `check-web.py` is unchanged; the panel was driven in Chromium instead.

**After it: a second copy.** `crates/hearthd/src/copies.rs`, not in CasaOS and asked for by the owner.

- One place for the whole server, in `meta`: `folder:<mount point>` or `cloud:<name>`. Offered are writable mounts under `/mnt`, `/media` and `/run/media`, and the data root when it is a mount, on another disk than the backups folder (compared by device, and by the parent disk of a partition where sysfs names one).
- `hearth-backups/<host>-<6 hex>/` in the place holds this server's archives under their own names. The random part keeps two servers with one name apart, so pruning (newest 7 per app) only ever touches this server's.
- `sync` is the only thing that copies: the newest archive of each app, the data archive first, each renamed into place once it is whole. It runs after a backup, when a place is chosen, and every hour. A failure is one warning alert, `backup-copy`, until a pass works.
- A folder place is written only while `/proc/self/mounts` has it. A cloud place goes through `rclone lsjson`, `copyto` and `deletefile` with the drive's own config, not its mount, whose cache says a file is written before it is uploaded.
- `Restore { id, file, copy }` with a listed `copy` folder fetches the archive into the backups folder and restores it as usual. An app that has no stack folder is allowed then, and a failed start leaves nothing of it.
- `check-server.py` covers both kinds of place, the second with a shim `rclone`.

## What this plan will not regress

These are Hearth's, they are tested, and no phase replaces them with the CasaOS equivalent:

- The compose file is shown before it is written, and a failed install keeps it (`ops::install`, `check-server.py`).
- Secrets in container environment are masked (`docker.rs`).
- The file browser cannot leave its root (`files::resolve`).
- Terminal and power stay opt-in flags.
- `fake-docker` remains the default test double for the CLI. Real Kiri and real Docker Engine are additional, and Hearth still reaches both through that same CLI.
- `crates/kit`, `crates/ui`, and `crates/proto` stay shared with Beacon. Phases that touch `kit` re-run Beacon's checks. `proto::net` is Beacon's and these phases do not change it.
- Alerts and ntfy (`crates/kit/src/notify.rs`). CasaOS's in-UI notify log is already covered by Hearth's event list.

## Dependencies the phases add

| Crate or host tool | Phase | Why it is added | Why an existing piece is not enough |
| --- | --- | --- | --- |
| Docker Engine | 0 and 13 | The default engine until Kiri's Linux packages meet decision 22 | CasaOS already requires it, and Kiri's packages are still beta |
| Kiri (`kiri.service`, `/run/kiri/docker.sock`) | 0 and 13, optional (`--with-kiri`) | The other engine, selectable now, default after the stable test | It speaks the Docker Engine API, so the existing CLI reaches it. A private runtime would throw away `--docker` and `fake-docker` |
| `ureq` | 2 and 14 | Download a store zip, and exchange an OAuth code | Already a dependency of `crates/kit` (`ureq` 3 in `crates/kit/Cargo.toml`). It moves to `[workspace.dependencies]` so `hearthd` and kit share one copy. Not a second HTTP stack |
| `zip` | 2, also used by 7 | Unpack a store and build a download archive, rejecting paths that escape the destination | No zip helper in the workspace. `unzip` on PATH is the path-traversal bug. The crate is declared in `[workspace.dependencies]`, next to `ureq` |
| `sha2` | 7 and 13 | Hash share tokens and check a release checksum | Already what `crates/kit/src/auth.rs` uses (`sha2` 0.10, `Sha256`). It moves to `[workspace.dependencies]`. Phase 7 exports kit's private `hash_token` instead of hashing beside it |
| `findmnt`, `lsblk`, `mount`, `umount` | 8 | Block devices and mounts | `sysinfo` reports usage of mounted filesystems. It does not mount them |
| `udevil`, `devmon` | 8 | USB auto-mount | CasaOS's installer already uses them. A private udev agent is a second daemon |
| `mergerfs` | 9 | The pool CasaOS calls merge storage | Reimplementing FUSE is the kind of new system this plan is avoiding |
| `mkfs.ext4` | 10 | Format one empty partition | Already on the target distros |
| `samba`, `smbcontrol`, `smbpasswd`, `mount.cifs` | 11 and 12 | Shares, and a Samba password set from stdin when a Hearth password changes | An embedded SMB server would be a new network service, and a second password database would drift from Samba's |
| `rclone` | 14 | Mount Dropbox, Drive, and OneDrive, and refresh their tokens | Hearth owns the OAuth screen (`ureq` plus a redirect). A vendor SDK would be a second implementation of the storage API rclone already mounts |

No other crate is added. In particular: no Docker SDK and no Kiri SDK, no Samba library, no YAML merge library, no template engine for the systemd unit (the unit file is checked in).

## Open questions

None. Privilege is decision 23 (phase 7c). The default engine is decision 22: Docker Engine until Kiri's Linux packages are no longer beta and its apt and dnf repository is published.

## Suggested order

Phase 0 is the gate. Its pull request records a non-skipped `check-docker.py` run on dockerd and one with `DOCKER_HOST=unix:///run/kiri/docker.sock`. Phases 1, 1b, 2, 2b, and 3 start after that, in that order. Then 4, 5, and 6. File work (7) can proceed beside 4–6 because it does not share the install path except the `zip` crate. Phase 7b (kit helpers) then phase 7c (the privileged helper) land before 8. Disks continue 9, 10. Accounts (12) land before Samba (11) so a share's users exist; phase 11 is what runs `smbpasswd -a`, through the helper. Cloud (14) can follow the file browser. The installer (13) is last, so the unit runs as `hearth`, `After=docker.service`, and Kiri is `--with-kiri`. Scheduled backups (15) follow phase 5's update path and the phase 0 gate.

The largest gaps, in the order a CasaOS user would hit them, are: Hearth has never talked to a real engine, Kiri or Docker; it cannot add a store URL or install that store's compose file unchanged, and it cannot tell that Kiri would refuse the file; it cannot mount disks, build a mergerfs pool, or share a folder; the file browser cannot copy or search names, though rename already moves inside the root; there is one user; backups are manual; and there is no installer, systemd unit, or self-update.
