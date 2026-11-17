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
2. **One process.** No Gateway and no MessageBus. Live updates stay on the WebSocket `hearthd` already broadcasts (`crates/hearthd/src/ws.rs`, `crates/proto/src/lib.rs`).
3. **One `docker` CLI, pointed at a socket.** Hearth already shells out to the binary named by `--docker` (`crates/hearthd/src/docker.rs`). That stays the only client. The engine behind it is chosen by `DOCKER_HOST` on that one process, which is how the Docker CLI and Kiri's CLI already select an engine. There is no engine trait, no plugin interface, and no Docker HTTP library. `fake-docker` keeps substituting the binary in tests. A second client would bypass `fake-docker` and fork every call.
4. **The compose file stays the contract the admin confirms.** CasaOS also stores a compose file per app. Hearth already shows it before install and writes it unchanged (`crates/web/src/store.rs`, `crates/hearthd/src/ops.rs`). Structured `x-casaos` fields are for display and for opening the UI. They are not a second copy of the ports and volumes.
5. **Official compose files are installed unchanged.** No rewriting of `/DATA` or `$AppID`. Hearth already injects `AppID`, `PUID`, `PGID`, and `TZ` into the compose environment (`crates/hearthd/src/main.rs`, `compose`).
6. **The merged pool's default mount is `/DATA`.** That is the mount point in the LocalStorage OpenAPI examples and the bind path in `CasaOS-AppManagement` `common/fixtures/sample.docker-compose.yaml`. An official app file only works if that path exists.
7. **Samba shares are not world-writable as root.** CasaOS writes `force user = root`, `guest ok = Yes`, and `create mask = 0777` (`CasaOS` `service/shares.go`). Hearth will not copy that. A share lists `valid users` from the Hearth accounts granted that share. Guest access is off unless the admin turns it on for that share. The generated file is a drop-in included from the distro's `smb.conf`.
8. **Store archives are unpacked in Rust, not by shelling out to `unzip`.** A zip can contain `../` paths. The `zip` crate is the one new dependency this plan adds, justified there and nowhere else until a later phase finds a real gap. HTTP downloads use `ureq`, which `crates/kit` already uses for notifications.
9. **Accounts are additional admins, not roles.** CasaOS-UserService exposes register, login, profile, password, avatar, and delete (`route/v1.go`). It does not expose roles. Hearth grows the same shape. `crates/kit` keeps the session cookie, Argon2, and lockout, and grows a way to hash and check a password that is not the single global hash, so Beacon's one-admin login stays as it is.
10. **Remote access stays an external reverse proxy or VPN.** CasaOS proxies ZeroTier at `/v1/zt/*` (`route/v1.go`). Embedding ZeroTier, or a ZimaClient-style tunnel, is a second product. The installer documents a reverse proxy for TLS. The service itself listens on the LAN port in decision 15.
11. **English catalog text.** `Meta::parse` already prefers `en_us`, `en_US`, `en_GB`, then `custom` (`crates/hearthd/src/apps.rs`). The UI is not translated in this plan.
12. **The dashboard does not grow a widget editor.** CasaOS's "widgets" are the resource tiles and the app grid. Hearth's Home already shows CPU, memory, disks, network, temperature, alerts, pins, and history (`README.md`, `crates/web/src/home.rs`, `crates/web/src/lib.rs`). New facts (a USB disk, a share, an update) appear on those existing surfaces.
13. **Destructive disk actions are their own phase and require the admin to type the device name.** Mounting an existing filesystem comes first. Creating a mergerfs pool comes next. Formatting a partition comes last, and never as part of another change.
14. **A real engine is a gate, not a follow-up.** Hearth has only run against `fake-docker` (`README.md` Status). Phase 0 runs the current install path against Kiri first and Docker Engine second, before any install-path change. Later phases that start containers extend that check when the engine is present, and skip with an explicit sentence when it is not. Where that check has to pass is the remaining open question.
15. **The installed unit listens on port 80 when it is free, otherwise 8787.** `install.sh` probes TCP 80 the way `casaos.sh` `Check_Port` does. If nothing is listening, the unit binds `0.0.0.0:80`. If 80 is taken, it binds `0.0.0.0:8787` and the script prints which one it chose. The UI does not change the port afterward.
16. **The first installer ships amd64 and arm64 only.** Those cover a PC, a NUC, and a 64-bit Raspberry Pi, the machines the CasaOS README marks as tested. The script still recognizes armv7 and riscv64, and exits with a clear sentence when the release tarball does not include that architecture. It does not download a missing build.
17. **A share link works without a Hearth login.** The token is 32 bytes from the OS random source, so the URL is unguessable. Only the SHA-256 of the token is stored, the same way session cookies are stored (`crates/kit/src/auth.rs`). Every link has an expiry (default 1 day, maximum 7) and a revoke button that deletes the hash. The link is read-only unless the admin turns on write for that one link. A read-only link can download the file or the folder and cannot upload, rename, or delete.
18. **Each Hearth user is a Samba user, and the passwords stay in step.** Setting or changing a Hearth password also sets the Samba password, in the same action. The password is passed to `smbpasswd -s` on stdin. It is never placed on the command line, written to a log, or stored in SQLite. SQLite keeps the Argon2 hash only, which cannot be turned back into a Samba password, so an account that already exists is synced the next time that person sets a password. The Unix account for that name has a locked password and `nologin` as its shell, so the Samba password does not become an SSH login. Removing a Hearth user runs `smbpasswd -x` for that name. A failed `smbpasswd` rolls back the Hearth password change, so the two cannot diverge quietly.
19. **Cloud drives get OAuth screens in Hearth for Dropbox, Google Drive, and OneDrive.** rclone does the storage work underneath. Hearth does not add a Dropbox, Google, or Microsoft SDK. The screen redirects to the provider, receives the code at `/api/cloud/<provider>/callback`, and exchanges it with `ureq`. The refresh token is written only into an rclone config via `rclone config create`, mode `0600`, under the Hearth data directory. SQLite stores the remote's name and provider, not the token. Mounting is `rclone mount` under a systemd unit. The admin pastes a client id and secret once per provider, into that same `0600` config. rclone's own client credentials are not copied into this repo: they are rclone's quota, not ours. When `rclone` is missing, the page names the package and does not pretend the account is connected.
20. **Scheduled backups and one-click restore are in the plan.** Phase 15. The manual archive Hearth already takes (`ops::backup`) is the operation the schedule runs. Restore is one confirmation, then a job.
21. **Self-update reads GitHub releases of this repository and ignores pre-releases.** Drafts are ignored too. The tag is compared with `CARGO_PKG_VERSION`. Apply still checks the sha256 published beside the tarball and still refuses to swap the binary when systemd did not start the process.
22. **The container engine is swappable. Kiri is the default. Docker Engine is the fallback.** Kiri is a Docker Engine API daemon written in Rust ([runkiri.com](https://runkiri.com)). On Linux it is `kiri.service`, and the socket is `/run/kiri/docker.sock`, group `kiri`, mode `0660` ([Kiri on Linux](https://docs.runkiri.com/linux/)). It is beta. Hearth's unit sets `DOCKER_HOST=unix:///run/kiri/docker.sock` for ordinary apps and keeps `--docker` as the CLI. A second flag, `--docker-fallback-host`, defaults to `unix:///var/run/docker.sock` and is used only for an app whose compose file needs something Kiri refuses. That flag is the socket, not a new client.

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

    The `kiri` group is root-equivalent: a member can run containers as root and mount any path ([Kiri on Linux](https://docs.runkiri.com/linux/)). The installer says that in the same sentence it uses for the `docker` group. The service user joins `kiri`. It joins `docker` only when Docker Engine is installed.

## How Hearth maps onto CasaOS today

Status words: **Have**, **Partial**, **Missing**.

Hearth's own "Not built" list (`README.md`) is the start: several servers in one UI, more users and roles, two-factor login, a reverse proxy with HTTPS, scheduled backups and one-click restore, VMs, RAID or ZFS, network shares. Of those, this plan takes up users (without roles), network shares, scheduled backups and one-click restore, and the installer and self-update. Several servers in one UI, roles, two-factor login, a built-in TLS proxy, VMs, and RAID or ZFS stay out, as [Scope](#scope) says.

### App store and install

| Feature | CasaOS | Hearth |
| --- | --- | --- |
| Bundled catalog of compose apps | Official store, published as a zip | **Have.** `catalog/Apps/*/docker-compose.yml`, twelve apps. `crates/hearthd/src/store.rs` |
| CasaOS on-disk layout `Apps/<name>/docker-compose.yml` | `service/appstore.go` `BuildCatalog` walks that tree and accepts `.yaml` as a fallback | **Partial.** `store::entries` reads `Apps/` and `apps::compose_file` accepts `compose.yaml`, `compose.yml`, `docker-compose.yml`, `docker-compose.yaml`. It does not read `category-list.json`, `recommend-list.json`, `featured-apps.json`, or a v2 `dist/` |
| Third-party store sources | `POST /appstore` with a zip URL. The sample config registers the official `store/main.zip` and `bigbeartechworld/big-bear-casaos` (`app-management.conf.sample`). `UpdateCatalog` downloads the zip and finds the `Apps/` directory inside | **Missing.** `--catalog DIR` is one local folder (`crates/hearthd/src/main.rs`) |
| Categories, recommendations, author filter, architecture filter | `GET /categories`, `GET /apps` filters, `category-list.json`, `recommend-list.json`. `ComposeAppStoreInfoList` drops apps whose `architectures` omit the host | **Partial.** Category is a free string on the app. Filters are client-side in `crates/web/src/lib.rs` (`sync_filters`). No architecture filter, no recommended row, no per-store grouping |
| `x-casaos` title, tagline, description, icon, category, `port_map` | Top-level block. See the field matrix below | **Have** for those fields. `apps::Meta::parse`. Icon must be `http://` or `https://` |
| `x-casaos` `id`, `main`, `index`, `scheme`, `architectures`, `version`, `tips`, screenshots, author, developer | Spec in `docs/specs/compose-and-x-casaos.md`. Runtime identity in `BuildCatalog` is the compose `name`, not the folder | **Missing.** Hearth's id is the lowercased folder name (`store::entry_id`). `port_map` wins over the container's published ports (`apps::assemble`), and the Open link is always `http://<host>:<port>` with no `index` and no `scheme` (`crates/web/src/app.rs`, `crates/web/src/tiles.rs`) |
| One-click install | `POST` install compose (`openapi.yaml` `installComposeApp`) | **Partial.** `ClientMsg::Install` copies the text to `<stacks>/<id>/compose.yaml` and runs `docker compose up -d`. The id must already be in the bundled catalog (`ops::install`). A file from another store is refused with "not in the catalog" |
| Edit before install, edit after | CasaOS apply-settings (`applyComposeAppSettings`) | **Have** for managed apps. The store page shows the YAML; `SaveCompose` writes it and runs `compose up -d --remove-orphans` |
| Custom compose, not from a store | UI import. v1 also exports compose (`ToComposeYAML`) | **Missing.** Install refuses an id that is not in the catalog |
| Custom install from `docker run` or a legacy app file | UI parses `docker run` (`CasaOS-UI` v0.4.17, `AppSection.vue`). `POST /convert?type=appfile` turns a legacy app file into compose (`route/v2/convert.go`) | **Missing** |
| Install progress and failure that keeps the file | Changelog 0.4.1; Hearth already keeps the file on failure | **Have.** Jobs stream command output (`crates/kit/src/jobs.rs`, `crates/web/src/jobs.rs`). A failed install leaves the compose file so it can be fixed |
| Start, stop, restart | `setComposeAppStatus` | **Have.** `SetApp`, `Restart` |
| Uninstall, with or without data | `uninstallComposeApp`. Data lives in the binds, often `/DATA/AppData/$AppID` | **Partial.** `Remove` runs `compose down` and can delete the stack folder. It does not know about data that the compose file bound outside that folder |
| Update from the store | `updateComposeApp` replaces the running app with the store's compose. `upgradableAppList` compares tags. `:latest` also checks the registry digest (`common/constants.go` `NeedCheckDigestTags`) | **Partial.** `CheckUpdates` compares local and registry digests (`ops::check_updates`, `docker::remote_digest`) and `Update` runs `compose pull` then `compose up -d`. It does not notice a store that changed the compose file, the tag, or the volume list |
| Health check after install | `checkComposeAppHealthByID` | **Missing** |
| Clone an installed app | Changelog 0.4.1 | **Missing** |
| Logs, per container | `composeAppLogs`; UI log view | **Have.** `Watch` streams logs (`crates/hearthd/src/ws.rs`) |
| Container terminal | v1 `DockerTerminal` | **Have**, off unless `--allow-terminal` (`crates/hearthd/src/term.rs`) |
| Host shell | v1 `/sys/wsssh` and `/sys/ssh-login` | **Have**, same flag, same opt-in warning in the README |
| Environment secrets masked | not a CasaOS claim; Hearth does it | **Have.** `crates/hearthd/src/docker.rs` |
| Ports, mounts, networks on the app page | container inspect | **Have.** `AppDetail` in `crates/proto/src/lib.rs`, `crates/web/src/app.rs` |
| Port already in use | OpenAPI schema `ComposeAppValidationErrorsPortsInUse` | **Missing.** Compose's own error comes back as job output, with no check beforehand |
| CPU and memory per app | v1 `AppUsageList` | **Have.** `docker stats` polling (`crates/hearthd/src/docker.rs`) |
| Pinned apps on the home grid | CasaOS app grid | **Have.** Pins in SQLite (`crates/hearthd/src/db.rs`) |
| Unmanaged containers still listed | CasaOS shows containers it did not install | **Have.** `apps::assemble` lists every Compose project and lone container. Only stacks under `--stacks` are `managed` |
| Backup of an app's folder | v1 `ArchiveContainer` | **Partial.** `Backup` tars the stack folder while the app is stopped (`ops::backup`). Restore is the manual `tar` command in the README. A schedule and one-click restore are phase 15 (decision 20) |
| Service-level `x-casaos` ports, volumes, env descriptions | Present on current store files (the Syncthing fixture). The v2 spec says the build strips them | **Missing**, on purpose. The admin edits the compose text. See decision 4 |

### Container engine

CasaOS assumes Docker. Hearth today does too: `--docker` defaults to `docker` (`crates/hearthd/src/main.rs`) and every call is that binary (`crates/hearthd/src/docker.rs`). Decision 22 changes the default engine, not the client.

| Feature | CasaOS | Hearth |
| --- | --- | --- |
| Run Compose apps | Docker, required by `casaos.sh` | **Partial.** The CLI is already configurable. The engine is whatever that CLI's default context is. There is no Kiri default, no per-app engine, and no warning when a compose file asks for a GPU, a macvlan, or a mount type other than bind, volume, or tmpfs |
| Talk to a chosen socket | CasaOS uses the local Docker daemon | **Missing.** `DOCKER_HOST` is not set by `hearthd`. `--docker PATH` is the whole switch |
| Install the engine | `get.docker.com` from `casaos.sh` | **Missing.** Phase 13 installs Kiri by default and Docker Engine only with `--with-docker` |

### Files

The file browser is off unless `hearthd --files DIR` (`crates/hearthd/src/files.rs`). Every path is confined to that directory. CasaOS browses the whole machine as root.

| Feature | CasaOS | Hearth |
| --- | --- | --- |
| List, download, upload, mkdir, rename, delete | `route/v1.go` groups `/folder`, `/file`, `/batch` | **Have**, inside the root. Upload limit is 2 GiB (`MAX_UPLOAD` in `crates/hearthd/src/main.rs`). Upload will not overwrite |
| Copy, move, multi-select | `POST /v1/batch/task` | **Missing** |
| Create and edit a text file | `POST /v1/file`, `GET /v1/file/content`, `PUT /v1/file` | **Missing** |
| Download several files as one archive | `GET /v1/batch` and `route/v2.go` `InitDir` | **Missing** |
| Image preview | `GET /v1/image` | **Missing.** A browser can show an image it downloaded; there is no preview route |
| Folder size | `GET /v1/folder/size` | **Missing** |
| Search | `GET /v1/other/search` | **Partial.** Ctrl+K jumps to apps and pages (`crates/web/src/palette.rs`). It does not search file names |
| Share a folder on the LAN | Samba, below | **Missing** |
| Peer-to-peer send (CasaConnect) | `GET /v1/file/ws`, `GET /v1/file/peers`. Changelog 0.3.0 | **Missing.** This plan uses a signed download link instead of a rendezvous protocol. See phase 7 |
| Share link | Documented for ZimaOS (`ZimaDocs` `source/zimaos/share-via-link.md`). CasaOS's share path is Samba plus CasaConnect | **Missing.** Decision 17: an unguessable token, an expiry, revocation, read-only unless write is turned on for that link, no login required |
| Cloud drives (Dropbox, Google Drive, OneDrive) | `GET/DELETE /v1/cloud`, `GET /v1/driver`. The wiki checklist names those three. The official installer does not install rclone; the Arch community instructions add it | **Missing.** Decision 19: OAuth screens in Hearth, rclone underneath |

### Storage

| Feature | CasaOS | Hearth |
| --- | --- | --- |
| Disk usage on the dashboard | `GET /v1/sys/utilization` and the storage list | **Have.** `crates/hearthd/src/host.rs` via `sysinfo`. Filesystems under 1 GiB and pseudo filesystems are hidden |
| SSD / HDD kind | disk list | **Have**, when sysinfo knows |
| SMART health, temperature, power-on hours | Installer pulls in `smartmontools`. Hearth reads `smartctl` | **Have.** `crates/hearthd/src/smart.rs`, every 30 minutes |
| Alerts for a full disk, a failing drive, heat, memory, a crashed app | notify log | **Have.** `crates/hearthd/src/alerts.rs`, pushed through ntfy or a webhook when an address is set (`crates/kit/src/notify.rs`) |
| List block devices that are not mounted | `GET /v1/disks` | **Missing.** Hearth lists mounted filesystems, not free disks |
| Mount and unmount an existing filesystem | `POST/DELETE /v2/local_storage/mount`, `DELETE /v1/disks` | **Missing** |
| Format, create a storage volume, remove it | `PUT /v1/storage` format, `POST /v1/storage`, `DELETE /v1/storage` | **Missing** |
| Merge disks with mergerfs ("CasaOS HD" at `/DATA`) | `GET/POST /v2/local_storage/merge`, `POST /merge/init`. OpenAPI `Merge` defaults `fstype` to `fuse.mergerfs`, `mount_point` example `/DATA`, options `defaults,allow_other,category.create=mfs,moveonenospc=true,minfreespace=1M` | **Missing** |
| USB auto-mount | `GET/PUT /v1/usb/usb-auto-mount`. Installer enables `devmon@devmon` and points udevil at `/DATA` (`get` `casaos.sh` `Configuration_Addons`) | **Missing** |
| Per-interface network, CPU power | `GetSystemUtilization` | **Partial.** Hearth sums physical NICs and skips `lo`, `docker`, `veth`, `br-`, `virbr`, `tailscale`, `tun`, `tap`, `wg`. No power reading |

### Shares and accounts

| Feature | CasaOS | Hearth |
| --- | --- | --- |
| Samba server, one share per folder | `route/v1/samba.go`, `service/shares.go` writes `/etc/samba/smb.casa.conf` and includes it from `/etc/samba/smb.conf` | **Missing** (README "Not built": network shares) |
| Connect to a remote SMB server | `GET/POST/DELETE /v1/samba/connections` | **Missing** |
| NFS | No dedicated route. LocalStorage `POST /mount` takes an `fstype`, so an NFS mount is a generic mount, not a separate screen | **Missing.** Phase 8's mount call is how NFS is attached. There is no NFS server in this plan |
| Accounts | UserService `route/v1.go`: register, login, refresh, list usernames, profile, password, avatar, per-user key/value, delete | **Partial.** One admin password, Argon2, 30-day sessions, five-failure lockout, setup code from another machine (`crates/kit/src/auth.rs`). No second user. Phase 12 adds admins and syncs each one to Samba (decision 18) |
| Roles, two-factor | not in the UserService routes | **Missing**, and out of scope (decision 9, and the README) |

### Dashboard, settings, notifications

| Feature | CasaOS | Hearth |
| --- | --- | --- |
| Resource widgets | README feature list; utilization API | **Have.** Home tiles, hour/day/week history (`crates/hearthd/src/db.rs`, `crates/web/src/home.rs`) |
| App grid with status | app list | **Have.** `crates/web/src/tiles.rs` |
| Activity list | notify log (`route/v1/notify.go`) | **Have.** `Event` log, kept across restarts |
| Push notifications | in-UI log | **Have**, ntfy or any URL that accepts the ntfy headers. CasaOS does not speak ntfy; this stays |
| External links on the dashboard | `GetSystemEntry` in `route/v1/system.go` | **Missing** |
| Change the manager's port from the UI | Gateway `PUT /v1/gateway/port`. The v1 handler `PutCasaOSPort` exists but the route is commented out in `route/v1.go` | **Missing.** The bind address is a flag. The installed unit sets it; the UI does not |
| Restart and shut down the machine | `PUT /v1/sys/state/:state` | **Have**, off unless `--allow-power` |
| Restart the manager | `POST /v1/sys/stop` exits the process and systemd restarts it | **Missing** |
| Search engine and wallpaper settings | Changelog 0.4.1 (startpage.com), UI wallpaper path | **Missing**, on purpose (decision 12) |
| Themes | CasaOS light/dark snapshots | **Have.** Four themes (`README.md`) |
| Command palette | CasaOS search | **Have** for apps and pages |

### Install, service, update

| Feature | CasaOS | Hearth |
| --- | --- | --- |
| Install script | `curl -fsSL https://get.casaos.io \| sudo bash` (`get` `casaos.sh`) | **Missing** |
| Uninstall script | `casaos-uninstall`, downloaded beside the install | **Missing** |
| systemd unit, enabled on boot | `casaos.service`, `Type=simple`, `Restart=always`, `User=root`, `WantedBy=multi-user.target` | **Missing.** `hearthd` is a process the admin starts |
| Architectures | Script maps `x86-64` to `amd64`, `aarch64` to `arm64`, `armv7` to `arm-7`, `riscv64` to `riscv64`. README "Hardware Compatibility" lists amd64, arm64, armv7 | **Missing** as a packaged install. The Rust workspace builds on the host's architecture. The first release ships amd64 and arm64 only (decision 16) |
| Distros the script accepts | Official: Debian 12, Ubuntu Server 20.04, Raspberry Pi OS (`CasaOS` `README.md`). Script's tested set is `debian`, `ubuntu`, `raspbian`. OpenWrt and Alpine abort. Anything else warns and asks. Community notes name Elementary, Armbian, Arch | **Missing** |
| Dependencies the script installs | `curl`, `smartmontools`, `parted`, `ntfs-3g`, `net-tools`, `whiptail`, `udevil`, `samba`, `cifs-utils`, and Docker from `get.docker.com` if missing. Refuses Docker older than 20. Refuses under 400 MB RAM. Warns under 5 GB free on `/` | **Missing.** Hearth's installer (phase 13) installs Kiri from `https://runkiri.com/install.sh` instead of Docker, and installs Docker Engine only when asked |
| Self-update of the manager | `GET /v1/sys/version/check` against `https://api.casaos.io/casaos-api/version`, `POST /v1/sys/update`, or `curl -fsSL https://get.casaos.io/update \| sudo bash` | **Missing.** Settings shows the crate version (`crates/web/src/settings.rs`). Phase 13 updates from this repo's GitHub releases and skips pre-releases (decision 21). App-image updates are a different feature and already exist |
| Version command | `casaos -v` | **Partial.** The version is shown in the UI via `CARGO_PKG_VERSION`. There is no `-v` flag |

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
4. Record `x-casaos.id` or `store_app_id` when the file has one.
5. Check that every bind source exists. Missing `/DATA/AppData/...` directories are created. A missing `/DATA` is a hard stop: the pool is not mounted, and inventing an empty directory would hide the data.
6. Print the `docker compose` project name CasaOS used and the id Hearth will use. They must be the same string, or `compose up` creates a second project beside the running one. When they differ, the report says so and the import skips that app until the admin renames one of them.
7. Register each `appstore =` URL from `/etc/casaos/app-management.conf`.

After the admin reviews the report, a second invocation with `--apply` runs `compose up -d` for each adopted id. Containers that are already running with that project name are adopted, not recreated, because Compose sees the same project and the same file.

**Settings that move by hand**

- Notification URL, pins, and the activity log are Hearth's. They start empty.
- The file browser root should be `/DATA` once the admin passes `--files /DATA`. It stays off until then.
- Samba shares keep being served by the existing `smbd` until phase 10 imports `smb.casa.conf` into Hearth's share list. The import reads the `path` lines and creates Hearth share records. It does not change the on-disk Samba files until the admin saves a share from the UI, and the first save switches the include to Hearth's file in one write.

## Phases

Each phase is one pull request. It lands tests in the same pull request. It does not add a dependency unless the phase says so and says why. It reuses `fake-docker`, the job runner, `apps::Meta`, `ureq`, `serde_yaml_ng`, and `sysinfo` before adding code. A phase that changes `crates/proto` bumps `VERSION` in `crates/proto/src/lib.rs`. A phase that changes `crates/kit` runs `scripts/check-net-server.py` as well as the Hearth checks, because Beacon links the same crate.

Review: the model that opens the implementation pull request is not the model that reviews it.

The checks named below already exist:

```sh
cargo test --workspace --exclude hearth-web --exclude beacon-web
python3 scripts/check-server.py
python3 scripts/check-web.py
```

`check-server.py` drives `hearthd` against `fake-docker`. `check-web.py` drives the page in headless Firefox. New behavior extends those scripts rather than adding a third harness, except the real-engine script in phase 0, which `fake-docker` cannot stand in for.

### Phase 0 — Real engines, Kiri first, then Docker

**Scope.** Prove the current install, start, stop, logs, update check, backup, and remove against a real engine. Kiri first, Docker Engine second. No new product behavior. The compose file is one published TCP port and one bind under a temp directory, which is inside what Kiri accepts (decision 22).

**Files.** `scripts/check-engine.py`. A short note in `README.md` under "Check it". This replaces the earlier name `check-docker.py`.

**Contract.** The script builds `hearthd` if needed. It runs the same scenario twice, passing `--docker` and a `DOCKER_HOST` into that `hearthd`:

1. `unix:///run/kiri/docker.sock`. Skip with the sentence "kiri not available" when `docker info` against that socket fails.
2. `unix:///var/run/docker.sock`, and only when `docker info` there is Docker Engine and not Kiri's symlink. Skip with "docker engine not available" otherwise.

Each half that runs installs the tiny file through the WebSocket, the same `ClientMsg` values `check-server.py` already sends, then checks the container with `docker ps` against that same socket, reads a log line, stops the app, and removes it. It does not pull the whole catalog. Exit 0 when every present engine passes and every absent engine prints its skip sentence. Exit non-zero when a present engine fails the scenario.

**Reuse.** The existing client messages, `--docker`, and `DOCKER_HOST`. No new crate. `fake-docker` stays the everyday stand-in.

**Risks.** Kiri is beta, and a laptop or a CI image often has neither engine. The skip sentences keep that case green. A pull from a registry can fail offline; the update-check assertion allows "registry unreachable" as a recorded skip of that one assertion, and still fails if `compose up` itself fails. The tiny file must not grow a GPU, a macvlan, or a non-bind mount, or the Kiri half fails for a reason that is Kiri's refusal rather than a Hearth bug.

**Tests.** `python3 scripts/check-engine.py` on a machine with Kiri, and again on one with Docker Engine. `check-server.py` stays the everyday check and must still pass.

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

**Contract.** Default `--docker-host` is `unix:///run/kiri/docker.sock`. `--docker-fallback-host` is `unix:///var/run/docker.sock`. Both go through the one binary from `--docker` (decision 3). `engine.rs` reads a compose file and returns the first matching row of the decision 22 table, or nothing. The store page shows that sentence before install and names the engine the app will use. If the fallback socket's `docker info` is not Docker Engine, the install button stays disabled and the sentence says Kiri cannot run this file and Docker Engine is not installed. A file with no match installs on Kiri. The choice is stored with the app. Every later `compose`, `logs`, and `stats` call for that app sets `DOCKER_HOST` to the matching socket. An app is never started on both.

**Reuse.** `serde_yaml_ng` to read the compose file, the same parser `check_compose` uses. `Docker::command` already builds the process; it gains an environment variable. `fake-docker` grows an `info` answer and, when `FAKE_DOCKER_ENGINE=kiri`, an error `Kiri does not support … yet` for a GPU reservation, so the detector tests do not need a real engine.

**Risks.** Kiri's beta list will move. The table cites the doc URLs and the date it was checked, and a refusal is a row in that table, not a string scraped out of a failed `compose up`. `/var/run/docker.sock` may be Kiri's symlink; the fallback is used only after `docker info` says the socket is Docker Engine. Two engines keep separate images, and `kiri import` is documented as Mac-only ([Kiri on Linux](https://docs.runkiri.com/linux/), "Commands on Linux"), so an app sent to Docker is pulled there, not copied. A compose file that bind-mounts `/var/run/docker.sock` is left unchanged (decision 5); on a machine where Docker owns that path, the container's socket is Docker's even when Hearth started the container on Kiri. The warning says so when the file contains that bind. The `kiri` group can mount any host path; the installer states that.

**Tests.** Cargo tests on compose fixtures: a bridge with `enable_ipv6` is allowed, a `macvlan` network warns, a GPU reservation warns, a `tmpfs` mount does not, a volume driver other than `local` warns. `check-server.py` with `FAKE_DOCKER_ENGINE=kiri` installs a plain file on the default socket and refuses a GPU file when the fallback info is not Docker. `check-web.py` opens the store and sees the warning on the GPU fixture. `check-engine.py` gains a second file, the GPU one, and runs it only against the Docker half; the Kiri half must not be asked to create it.

### Phase 2 — Store sources

**Scope.** More than one catalog. A source is either a local directory or an HTTPS URL of a zip that contains `Apps/`. Refresh on a timer and from the store page.

**Files.** New `crates/hearthd/src/sources.rs`. `crates/hearthd/src/store.rs`, `crates/hearthd/src/db.rs`, `crates/hearthd/src/main.rs`, `crates/proto/src/lib.rs`, `crates/web/src/store.rs`. `crates/hearthd/Cargo.toml` gains the `zip` crate.

**Contract.** SQLite table `sources(id, kind, url_or_path, etag, fetched_at)`. `kind` is `dir` or `zip`. The bundled `./catalog` is the first `dir` source and cannot be removed. `POST` is a new `ClientMsg::AddSource { url }` and `RemoveSource { id }`. Listing unions every source. The same compose `name` from two sources is shown once, with both source names, and install uses the first. Download follows redirects, rejects a non-HTTPS URL, caps the zip at 50 MB, and rejects a zip entry whose path escapes the destination. `category-list.json` and `recommend-list.json` are read when present. Recommended apps are flagged, not filtered out.

**Reuse.** `ureq` for the download, the same HTTP stack as `crates/kit/src/notify.rs`. `zip` is new: shelling out to `unzip` is how a hostile store writes outside the cache directory, and Hearth has no safe unzip helper today. Nothing in the workspace reads zip files.

**Risks.** A large store makes the first refresh slow. The job runner already streams long work; refresh is a job. A zip that is a GitHub archive has a top-level folder; `StoreRoot`'s walk ("find a directory named `Apps`") is the rule, reimplemented in `sources.rs` and tested on a zip with a prefix.

**Tests.** `check-server.py` serves a small zip on 127.0.0.1 over HTTPS with a generated certificate, or plain HTTP allowed only for loopback in tests. Assert the app appears, a path-traversal zip is refused, and a second source with the same `name` does not duplicate the row. Cargo tests cover `StoreRoot` and the size cap without the network.

v2 `dist/` is phase 2b only if phase 2's zip of a v1 store is not enough to install the official `main.zip`. The official sample URL is a v1 zip, so v2 is the next pull request, not this one.

### Phase 2b — v2 store output

**Scope.** A source whose root contains `store.json` and `apps/<id>/docker-compose.yml`.

**Files.** `crates/hearthd/src/sources.rs`, `store.rs`.

**Contract.** `meta.json` fills the fields the v2 build removed from the compose file (`docs/specs/compose-and-x-casaos.md`, the "moves to meta.json" list). The bytes written to the stack folder are the store's `docker-compose.yml`, not a file Hearth assembled. `store.json`'s `store_id` is the source name.

**Reuse.** The phase 2 source table. `kind` gains `v2`.

**Risks.** A store that publishes both `Apps/` and `dist/` must be detected as v2 when `store.json` exists, so Hearth does not list every app twice.

**Tests.** A fixture tree under `crates/hearthd/tests/fixtures/v2-store/` with one app. Cargo test lists it and returns the compose bytes unchanged.

### Phase 3 — Install an official compose file unchanged

**Scope.** Remove the bundled-catalog gate. Create parents for binds inside the data root. Fail closed when some other bind source does not already exist. Check the published port is free before `compose up`.

**Files.** `crates/hearthd/src/ops.rs` (`install`), `store.rs` (`check_compose` grows a bind check), `crates/hearthd/src/main.rs` only if the data root needs a flag.

**Contract.** `ClientMsg::Install` accepts an id that any source can resolve. New flag `--data-root` defaults to `/DATA` when that directory exists, and to `<data>/DATA` otherwise, so a laptop run without a pool still works. Hearth creates missing parents only inside an existing `--data-root` or inside the stack folder. It does not create `--data-root`. A bind of `/DATA` when `/DATA` is missing is an error, matching the migration rule. Any other bind source that does not already exist is an error naming the path. A source that exists is left as the file wrote it. A port collision returns a `ServerMsg::Error` before any container is created.

**Reuse.** `compose()` already sets the variables. `check_compose` already parses YAML.

**Risks.** Creating directories the admin did not expect. The prefix rule is the mitigation: Hearth creates children of an existing `--data-root` and of the stack folder, and nothing else. A missing path outside those two is reported and not created. An existing socket such as `/var/run/docker.sock` is mounted only when the confirmed file says so.

**Tests.** Extend `check-server.py` with a source whose compose binds `$AppID` under the temp data root, and with a compose that binds a path that does not exist outside that root, which must be refused and not written. `check-engine.py` installs that same file on Kiri and checks the bind directory was created and the container is running. This is the first phase whose merge requires a machine where the Kiri half of `check-engine.py` does not skip.

### Phase 4 — Custom install

**Scope.** Paste a compose file, or paste a `docker run` command, and install it as a managed stack. This is the CasaOS "custom install" path.

**Files.** `crates/hearthd/src/runline.rs` (new, the `docker run` parser), `ops.rs`, `crates/proto/src/lib.rs` (`ClientMsg::InstallCustom`), `crates/web/src/store.rs`.

**Contract.** `InstallCustom { name, text }` where `text` is either a compose file or a single `docker run` line. The parser accepts `docker run` with `--name`, `-p`/`--publish`, `-v`/`--volume`, `-e`/`--env`, `--restart`, and the image. It rejects `--privileged` and the host network, with the reason. A volume whose source does not exist is held to the phase 3 rule: created only inside the data root or the stack folder, refused otherwise. The result is a compose file the admin sees before confirm, then the phase 3 install path. The stack id comes from `--name` or from the image name, passed through `valid_id`.

**Reuse.** Phase 3's installer. No Docker CLI parser crate: the accepted flag set is small, and a general parser would accept flags this phase is refusing.

**Why this is written here.** Nothing in the workspace turns a `docker run` string into compose. CasaOS does the conversion in the Vue app (`AppSection.vue`), which Hearth cannot call.

**Risks.** A command with shell quoting. The parser handles single and double quotes and refuses a line it cannot tokenize, rather than guessing.

**Tests.** Table tests in `runline.rs` for the official-shaped cases (port, volume, env, restart) and for `--privileged`. `check-server.py` installs a pasted compose and a `docker run` line through `fake-docker`. `check-web.py` opens the custom-install sheet, pastes a compose file, and sees the preview.

### Phase 5 — Updates that follow the store

**Scope.** An installed app with a `store_id` is updatable when the store's compose `version`, image tag, or file hash differs from the installed file. `:latest` keeps today's registry digest check.

**Files.** `crates/hearthd/src/ops.rs`, `docker.rs` only if the digest helper needs a tag split, `crates/proto/src/lib.rs` (`App.update` stays a bool; the event text says whether the store file or the registry changed).

**Contract.** `Update` for a store app writes the store's compose file the same way `SaveCompose` writes an edit, then `compose pull` and `compose up -d`. A digest-only update does not replace the compose file. `UpdateAll` does both kinds.

**Reuse.** `SaveCompose` and `check_updates`.

**Risks.** Replacing a compose file the admin edited. If the installed file's hash differs from the hash recorded at install, the update stops and the error tells the admin to open the file. Hearth does not merge YAML.

**Tests.** `check-server.py` with two copies of a tiny store, the second changing the image tag. `fake-docker` already tracks outdated images; the store-file case does not need it. `check-engine.py` updates the tiny file's tag against a local image on Kiri, so it does not depend on Docker Hub.

### Phase 6 — Adopt a CasaOS app directory

**Scope.** The migration command in [Migration](#migration-from-an-existing-casaos-install). No UI yet beyond a report on stdout. The UI can come after the command has been run against a fixture.

**Files.** `crates/hearthd/src/adopt.rs`, `main.rs` (`--import-casaos`, `--apply`, `--adopt-in-place`).

**Contract.** As the migration section. Exit code 0 when the report is clean, 1 when any app was skipped.

**Reuse.** `Meta::parse`, `valid_id`, phase 3's bind check.

**Risks.** Adopting a running project's files and then changing them. `--apply` is a separate invocation so a dry run cannot start containers. The command refuses to run when `--demo` is set.

**Tests.** A fixture tree shaped like `/var/lib/casaos/apps` plus an `app-management.conf`. Cargo test runs the dry run. `check-engine.py` adopts a stack that is already `compose up`'d on Kiri under the same project name and checks Hearth lists it as managed without recreating the container (the container id stays the same). An adopted file that asks for macvlan is recorded as a Docker app and is not started on Kiri.

### Phase 7 — File manager gaps

**Scope.** Copy, move, write a text file, download a selection as a zip, and a signed download link. Still confined to `--files`.

**Files.** `crates/hearthd/src/files.rs`, `crates/web/src/files.rs`, `crates/hearthd/src/db.rs` for share tokens.

**Contract.** `Action` gains `Copy { from, to }` and `Move { from, to }`. `GET/PUT /api/files/text?path=` reads and writes a file under 1 MiB. `POST /api/files/archive` with a list of paths returns a zip built with the phase 2 `zip` crate. `POST /api/files/share` returns a URL whose token is 32 random bytes. The row stores SHA-256 of the token, the path, the expiry, and a write flag that defaults to false (decision 17). Expiry defaults to 1 day and cannot be set past 7. `DELETE` on the share revokes it. `GET /s/<token>` looks up the hash and, when the write flag is false, allows only download of that file or a zip of that folder. Upload, rename, and delete on a read-only link get 403. No session cookie is required. `files::resolve` runs again at request time.

**Reuse.** `files::resolve` for every path. The session code's "store the hash, not the token" pattern in `crates/kit/src/auth.rs`. `zip` from phase 2.

**Risks.** A token is a capability. The UI shows the expiry, the read-only state, and a revoke button. Tokens are not created for a path outside the root, because `resolve` runs before insert. CasaConnect's peer rendezvous is not built; a link is the share this phase delivers.

**Tests.** `check-server.py` copies, moves, writes, zips, creates a link, downloads it without a cookie, checks that a POST to a read-only link is refused, checks that revoke makes the same URL 404, and checks a `../` path inside the archive request is refused. `check-web.py` creates a folder, uploads, and downloads.

### Phase 8 — Disks, mount, USB

**Scope.** List free disks. Mount and unmount a filesystem that already has a type. Toggle USB auto-mount. No formatting and no mergerfs yet.

**Files.** New `crates/hearthd/src/disks.rs`. `crates/hearthd/src/host.rs` keeps the usage numbers. `crates/proto/src/lib.rs` gains `BlockDev`. `crates/web/src/lib.rs` storage section. `main.rs` flags `--allow-mount`.

**Contract.** `--allow-mount` is off by default, same pattern as `--allow-power`. When on, `hearthd` may run `findmnt --json`, `lsblk --json`, `mount`, and `umount`. Mount sources must be a `/dev/` node `lsblk` reported. Mount points must be empty directories under `/mnt/hearth` or the existing `/DATA` children. USB auto-mount shells out to `udevil` and `devmon` when they exist, because that is what CasaOS's installer configures, and writes a systemd drop-in only to enable `devmon@<hearth user>`. When `udevil` is absent the toggle returns a clear error naming the package, and does not grow a udev daemon.

**Reuse.** `sysinfo` for the live usage tiles. `findmnt` and `lsblk` are util-linux, already on the distros CasaOS supports. No new crate.

**Why not a Rust mount library.** The kernel mount API needs `CAP_SYS_ADMIN` and a careful flag set. The `mount` binary is what the host's fstab and CasaOS already use (`CasaOS-LocalStorage` talks about mount records; the installer uses udevil). Hearth stays a caller.

**Risks.** Unmounting `/` or `/DATA` while apps are running. The unmount call refuses the mount point `/`, the stacks directory, and `--data-root` while any managed app is running. A PATH shim in tests replaces `lsblk`, `findmnt`, `mount`, and `umount` so `check-server.py` never touches the developer's disks.

**Tests.** Unit tests parse recorded `lsblk --json` and `findmnt --json` fixtures. `check-server.py` runs with the shim and checks a fake USB disk appears and that unmount of `/` is refused. `check-engine.py` is unchanged. A note in the phase PR says a real USB stick is a manual check, not CI.

### Phase 9 — Mergerfs pool

**Scope.** Combine mounted filesystems into one directory at `--data-root` (default `/DATA`) using the `mergerfs` binary and the options from the LocalStorage OpenAPI `Mount` example.

**Files.** `crates/hearthd/src/disks.rs`, the storage section of `crates/web/src/lib.rs`.

**Contract.** `ClientMsg::SetPool { members: Vec<String> }`. Members are mount points phase 8 already mounted. Hearth writes a systemd mount unit `mnt-hearth-pool.mount` (or `DATA.mount` when the point is `/DATA`) so the pool returns at boot, and runs `systemctl start` on it. Removing a member is refused while any compose file under the stacks directory binds a path on the pool; the error names the apps.

**Reuse.** systemd, which phase 13 also uses for `hearthd` itself. The `mergerfs` package is a host dependency the installer pulls in, not a crate.

**Risks.** A pool that hides the member disks. The UI keeps listing the members. Creating the pool does not move files; the first create on a non-empty `/DATA` is refused unless the directory is already a mergerfs mount (the migration case).

**Tests.** A shim `mergerfs` and a shim `systemctl` record the arguments. Cargo test checks the option string matches the OpenAPI example. No CI machine formats or mounts a real pool.

### Phase 10 — Format a partition

**Scope.** One operation: format a single empty partition and then mount it through phase 8.

**Files.** `disks.rs`, storage UI.

**Contract.** The admin types the device node, which must match a partition `lsblk` shows with no mount point and no children. The command is `mkfs.<fstype>` for `ext4` only in this phase. NTFS and exfat stay "mount what is already there" via the packages the installer added (`ntfs-3g`), not formats Hearth creates.

**Reuse.** `mkfs.ext4` from e2fsprogs, which Debian and Ubuntu already install.

**Risks.** This is the destructive phase. The typed-name check is the mitigation, covered by a test that a mismatched confirmation does nothing. The shim `mkfs.ext4` records the call and the real binary is not on the test PATH.

**Tests.** `check-server.py` with the shim. No real format in CI, ever.

### Phase 11 — Samba and remote shares

**Scope.** Share a folder over SMB. Connect to a remote SMB share. NFS is a phase 8 mount with `fstype=nfs`, not a second screen.

**Files.** New `crates/hearthd/src/shares.rs`. `files.rs` only to add a "share" action that calls it. Web files page and a short storage/shares section.

**Contract.** Shares are rows in SQLite. Saving regenerates `/etc/samba/hearth.conf` and ensures `smb.conf` has `include = /etc/samba/hearth.conf`. The generated stanza sets `path`, `read only` from the share, `guest ok` from the share (default no), and `valid users` to the Hearth usernames granted that share. It does not set `force user`. Those usernames are Samba accounts created in phase 12 (decision 18). Reloading is `smbcontrol all reload-config`. A remote share is `mount -t cifs` with credentials in a file under the Hearth data directory, mode `0600`, not in the compose file and not in the SQLite row (the row stores the path of the credentials file).

**Reuse.** The system's Samba. Hearth does not embed an SMB server. Fruit options from CasaOS's `InitSambaConfig` (`min protocol = SMB2`, the `fruit:` lines) are written once into a `[global]` snippet if the admin turns on "Mac clients", because they are part of the CasaOS-generated config, not a new protocol.

**Risks.** Replacing a distro's `smb.conf`. Hearth only adds an include line, and refuses to start if `smb.conf` is not writable, telling the admin the line to add. Existing `smb.casa.conf` is left untouched until the migration import in phase 6's follow-up inside this PR: read `path =` lines, insert share rows, and stop. The include file changes only when the admin saves.

**Tests.** Unit test the generated stanza against a golden string that includes `valid users = alice` and excludes `force user`. `check-server.py` with `smbcontrol` and `mount` shimmed. When `smbd` is actually installed, `check-samba.py` creates a share and reads it back with `smbclient`; otherwise it skips with a sentence. The password-sync test lives in phase 12, with `smbpasswd` shimmed.

### Phase 12 — Accounts

**Scope.** More than one person can log in. Each is an admin. No roles, no per-app ACLs.

**Files.** `crates/kit/src/auth.rs` (hash and check a password given a hash, so the one-global-hash Beacon path stays). `crates/hearthd/src/db.rs` table `users`. `crates/web/src/settings.rs`.

**Contract.** The first password becomes the first user, as today's first-run flow. A name matches `^[a-z][a-z0-9_-]{0,30}$`, which Samba and a Unix account both accept. Settings can add a user with a name and a password of at least 8 characters, and can remove a user who is not the last one. Sessions stay the kit session table, with the user id stored beside the token. On create, change, and delete, Hearth also updates Samba (decision 18): `useradd --system --shell /usr/sbin/nologin` if the Unix account is missing, `passwd -l` so the account cannot SSH, then `smbpasswd -a -s` with the password on stdin. Delete runs `smbpasswd -x` and `userdel`. If `smbpasswd` fails, the Hearth password is put back to the previous hash and the UI says the two were not changed. The service account that runs `hearthd` is not a share login.

**Reuse.** Argon2 and the lockout in `auth.rs`. Beacon's routes keep calling the single-hash helpers, so Beacon's behavior does not change. `smbpasswd` is the Samba tool already assumed by phase 11. No second password store.

**Risks.** A kit change that breaks Beacon's login. The phase runs `check-net-server.py` and `check-net-web.py`. A password in argv would show up in `ps`; the contract forbids that, and the test reads the shim's recorded stdin against an empty argv. An existing Hearth password cannot be pushed to Samba until that person sets it again, because only the Argon2 hash is on disk. The UI says so once, on the settings page, after this phase.

**Tests.** `check-server.py`: second user logs in, wrong password locks, the last user cannot be deleted, and the `smbpasswd` shim records the password on stdin and not in argv. A shim that exits non-zero leaves the old Hearth hash in place. Existing first-run assertions stay.

### Phase 13 — Installer, systemd, uninstall, self-update

**Scope.** The packaging half of "runs on an existing Linux".

**Files.** `scripts/install.sh`, `scripts/uninstall.sh`, `scripts/hearthd.service`, `crates/hearthd/src/update.rs`, settings UI, `README.md` "Build and run".

**Contract.**

- `install.sh` checks it is Linux, maps architecture the way `casaos.sh` `Check_Arch` does, and continues without a prompt on Debian, Ubuntu, and Raspberry Pi OS. Other distros print the warning and continue only with `--yes`. OpenWrt aborts. Release tarballs exist for amd64 and arm64 only (decision 16). armv7 and riscv64 get an exit message, not a download. Kiri's Linux packages are the same two architectures ([Kiri on Linux](https://docs.runkiri.com/linux/)).
- The engine it installs by default is Kiri, via `https://runkiri.com/install.sh`, unless `kiri.service` is already running. `--with-docker` also installs Docker Engine from `get.docker.com` and refuses a Docker older than 20. Without that flag, Docker is left untouched.
- It creates system user `hearth`, in group `kiri`, home `/var/lib/hearth`. The script prints that the `kiri` group can run containers as root, the same warning Kiri's own installer prints. With `--with-docker` it also adds `hearth` to the `docker` group. This account runs the service. Share logins are the human users from phase 12, not this account.
- It installs the release tarball's `hearthd` to `/usr/local/bin/hearthd` and the web assets to `/usr/local/share/hearth/web`.
- The unit is `Type=simple`, `User=hearth`, `Restart=always`, and `After=kiri.service`. `ExecStart` binds `0.0.0.0:80` when that port is free, and `0.0.0.0:8787` otherwise (decision 15), with `--data /var/lib/hearth --web /usr/local/share/hearth/web --docker-host unix:///run/kiri/docker.sock`. `--docker-fallback-host` is set only when `--with-docker` was used. Terminal, files, power, and mount stay off. The admin turns them on by editing the unit, which the script prints. Hearth's own calls set `DOCKER_HOST`, so they do not follow whoever currently owns `/var/run/docker.sock`.
- Packages pulled in now: `smartmontools`. `samba`, `cifs-utils`, `udevil`, `mergerfs`, and `ntfs-3g` are installed when the matching phase has landed; until then the script does not install them.
- `uninstall.sh` disables and stops the unit, removes the binary, the unit, and the web assets, and leaves `/var/lib/hearth` and `/DATA` in place. `--purge` deletes `/var/lib/hearth` and refuses to delete `/DATA`.
- Self-update: `GET` the GitHub releases API for this repository. Skip any release with `prerelease` or `draft` set (decision 21). Compare the newest remaining tag with `CARGO_PKG_VERSION`, and show "update ready" in Settings. Apply downloads the tarball for the running architecture (amd64 or arm64), checks a sha256 published next to it, swaps the binary and web assets into place, and restarts the unit. Apply is refused when the process was not started by systemd, because there is no unit to restart and a swapped binary would not be the one running.

**Reuse.** The release tarball is the same artifact `cargo build --release` plus `scripts/build-web.sh` already produce. No new updater framework.

**Risks.** A bad download replacing a good binary. The swap is write-to-temp, checksum, `rename` over the binary, and the previous binary is kept as `hearthd.prev` so the unit can be pointed back by hand. A checksum mismatch deletes the temp file and does not restart.

**Tests.** `install.sh --print-unit` prints the unit and the architecture and does not touch the system; a cargo-free shell test diffs it against `scripts/hearthd.service`. The printed unit contains `--docker-host unix:///run/kiri/docker.sock` and does not contain a fallback host. `install.sh --print-unit --with-docker` adds the fallback socket. A second invocation with port 80 reported busy prints `8787`. `check-server.py` points self-update at a local fake release server that serves one pre-release and one stable release, feeds a bad checksum and a good one, and asserts the pre-release is ignored and only the good stable checksum reports ready to apply. The test does not exec the restart. `check-engine.py` is unchanged.

### Phase 14 — Cloud drives

**Scope.** Connect Dropbox, Google Drive, and OneDrive from a Hearth screen, then mount the remote into the file browser. CasaOS exposes this as list and unmount (`GET/DELETE /v1/cloud`, `GET /v1/driver`).

**Files.** New `crates/hearthd/src/cloud.rs`. `crates/web/src/files.rs` and a connect sheet. `crates/hearthd/src/db.rs` for the remote row (name, provider, mount point). The installer package list gains `rclone` once this phase exists.

**Contract.** Decision 19. The connect sheet is a Hearth page per provider. `hearthd` redirects the browser to the provider's authorize URL and receives the code at `/api/cloud/<provider>/callback`. The token exchange is `ureq` against that provider's token URL. The refresh token is passed to `rclone config create <name> <type> token <json>` with `--config` pointed at `<data>/rclone.conf`, created mode `0600`. The client id and secret the admin pasted live in that same file, not in SQLite and not in the repo. SQLite remembers the remote name, the provider, and the mount point `/mnt/hearth/cloud/<name>`. Mount and unmount are `rclone mount` and `fusermount -u`, supervised by a systemd unit `rclone-<name>.service` so the mount is not a child `hearthd` can lose. The file browser shows the mount as a root it can switch to. The authorize URL asks for the read/write scope rclone documents for that backend, because the mount is the admin's own drive. When `rclone` is absent the sheet says which package to install and does not start the redirect.

**How rclone fits.** rclone already speaks all three storage APIs, refreshes tokens, and mounts them as a directory. Hearth's new code is the screen, the OAuth redirect, and the config-file handoff. A Dropbox, Google, or Microsoft crate would duplicate the protocol rclone mounts with, and would leave a second token store beside `rclone.conf`.

**Reuse.** `ureq`, already chosen for store downloads. `rclone` on the host. No new crate.

**Risks.** A token in a log line or in the WebSocket. The callback handler writes the token only into the rclone config and does not emit it. The OAuth `state` parameter is a random value stored in the session, checked on return, so another site cannot finish the redirect. A FUSE mount that outlives a crashed `hearthd` is the systemd unit's job.

**Tests.** `check-server.py` uses a shim `rclone` that records `config create` and `mount` arguments, and a local HTTP stub that plays the token endpoint. The test walks the redirect, asserts the token JSON landed in the config path and not in the SQLite row, and asserts the file mode is `0600`. A real Dropbox login is a manual check. `check-web.py` opens the connect sheet and sees the three providers.

### Phase 15 — Scheduled backups and one-click restore

**Scope.** Decision 20. A managed app can be backed up on a schedule, and an archive can be restored from the app page in one confirmation. This is the README item "scheduled backups and one-click restore". CasaOS's routes only expose an archive action, which today's `Backup` already matches; the schedule and the restore button are Hearth's.

**Files.** `crates/hearthd/src/ops.rs` (`backup`, `prune_backups`), `crates/hearthd/src/db.rs` for the schedule row, `crates/hearthd/src/main.rs` for the due-check loop, `crates/proto/src/lib.rs` (`ClientMsg::SetBackupSchedule`, `ClientMsg::Restore`), `crates/web/src/app.rs`.

**Contract.** Each managed app has a schedule of `off`, `daily`, or `weekly`, stored in SQLite, default `off`. The existing one-second loops gain a check: when an app is due, Hearth runs the same stop, `tar`, start sequence as `Backup`, then `prune_backups` keeps the newest 7 archives for that app. Restore is `Restore { id, file }`. The file must be a name in the backups directory for that app; a path with a slash or `..` is refused. The UI asks once. The job stops the app, renames the stack folder to `<id>.before-restore`, extracts the archive into the stack folder, and runs `compose up -d`. If `up` fails, the job moves `<id>.before-restore` back and says so. On success it deletes the aside folder. The clock is `hearth_kit::now`, so a test inserts a due row without waiting a day.

**Reuse.** `ops::backup`, `prune_backups`, the job runner, and `tar`. No cron daemon and no new crate. The schedule loop is another task next to `update_loop` and `smart_loop` in `main.rs`.

**Risks.** A restore over a stack the admin edited after the archive was taken. The confirmation names the archive's time and the app. The aside folder is the rollback. A schedule that stops an app every night is visible on the app page, and the default is off, so installing Hearth does not start stopping apps.

**Tests.** `check-server.py` sets a schedule, marks it due, checks a new archive appears and an eighth archive is pruned, then restores an older archive and checks the compose file matches that archive. A `..` archive name is refused and the stack folder is unchanged. `check-engine.py` restores the tiny app on Kiri and checks the same container name comes back running. `check-web.py` opens the app page, sees the schedule control, and confirms a restore.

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
| Kiri (`kiri.service`, `/run/kiri/docker.sock`) | 0 and 13 | The default engine | It speaks the Docker Engine API, so the existing CLI reaches it. A private runtime would throw away `--docker` and `fake-docker` |
| Docker Engine | 0 and 13, optional | Fallback for the rows in decision 22 | Kiri refuses those rows today. Hearth does not reimplement GPUs or macvlan |
| `zip` | 2, also used by 7 | Unpack a store and build a download archive, rejecting paths that escape the destination | No zip helper in the workspace. `unzip` on PATH is the path-traversal bug |
| `ureq` | 2 and 14 | Download a store zip, and exchange an OAuth code | Already used by `crates/kit/src/notify.rs`. Not re-exported, so `hearthd` depends on it directly rather than growing a second HTTP stack |
| `findmnt`, `lsblk`, `mount`, `umount` | 8 | Block devices and mounts | `sysinfo` reports usage of mounted filesystems. It does not mount them |
| `udevil`, `devmon` | 8 | USB auto-mount | CasaOS's installer already uses them. A private udev agent is a second daemon |
| `mergerfs` | 9 | The pool CasaOS calls merge storage | Reimplementing FUSE is the kind of new system this plan is avoiding |
| `mkfs.ext4` | 10 | Format one empty partition | Already on the target distros |
| `samba`, `smbcontrol`, `smbpasswd`, `mount.cifs` | 11 and 12 | Shares, and a Samba password set from stdin when a Hearth password changes | An embedded SMB server would be a new network service, and a second password database would drift from Samba's |
| `rclone` | 14 | Mount Dropbox, Drive, and OneDrive, and refresh their tokens | Hearth owns the OAuth screen (`ureq` plus a redirect). A vendor SDK would be a second implementation of the storage API rclone already mounts |

No other crate is added. In particular: no Docker SDK and no Kiri SDK, no Samba library, no YAML merge library, no template engine for the systemd unit (the unit file is checked in).

## Open questions

1. **Where `check-engine.py` has to pass.** Phase 0 skips an engine that is not installed, so a machine with neither Kiri nor Docker stays green. Phases 3, 5, 6, and 15 are not done until the Kiri half has run without skipping. Phase 1b's fallback path is not done until the Docker Engine half has run without skipping. This repo's CI has neither engine today. Is each of those runs this project's CI, or a manual run recorded on the pull request?

## Suggested order

0 (Kiri, then Docker Engine), 1, 1b, 2, 2b, 3, then the Kiri half of the real-engine check must be green before 4, 5, 6, and 15. The Docker half must be green before 1b's fallback is called done. File work (7) can proceed in parallel with 4–6 because it does not share files with install except `zip`. Disks (8, 9, 10) wait until phase 3 has settled `--data-root`. Accounts (12) land before Samba (11), so a share's `valid users` already have Samba passwords. Cloud (14) can follow the file browser (7); it does not wait on disks. The installer (13) is last, so the unit, the port choice, the Kiri package, the optional Docker package, the amd64 and arm64 tarballs, and the package list cover every flag the earlier phases added.

The largest gaps, in the order a CasaOS user would hit them, are: Hearth has never talked to a real engine, Kiri or Docker; it cannot add a store URL or install that store's compose file unchanged, and it cannot tell that Kiri would refuse the file; it cannot mount disks, build a mergerfs pool, or share a folder; the file manager cannot copy, edit, or share; there is one user; backups are manual; and there is no installer, systemd unit, or self-update.
