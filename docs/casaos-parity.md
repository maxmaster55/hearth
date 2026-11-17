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

CasaOS is several services behind one UI. The user-facing behavior was taken from the route tables and the app-store spec, not from the README's six marketing bullets.

## Decisions

These are settled for the phases below. Open points are in [Open questions](#open-questions), not here.

1. **Hearth is a service on the host's Linux, not an OS.** The installer refuses to touch the bootloader, the package manager's kernel, or the distro's own upgrade path. Self-update replaces the `hearthd` binary and the web assets, then restarts the Hearth unit.
2. **One process.** No Gateway and no MessageBus. Live updates stay on the WebSocket `hearthd` already broadcasts (`crates/hearthd/src/ws.rs`, `crates/proto/src/lib.rs`).
3. **Docker through the `docker` binary Hearth already shells out to** (`crates/hearthd/src/docker.rs`). `fake-docker` keeps substituting that binary in tests. A Docker HTTP client library would bypass `fake-docker` and add a second implementation of the same calls.
4. **The compose file stays the contract the admin confirms.** CasaOS also stores a compose file per app. Hearth already shows it before install and writes it unchanged (`crates/web/src/store.rs`, `crates/hearthd/src/ops.rs`). Structured `x-casaos` fields are for display and for opening the UI. They are not a second copy of the ports and volumes.
5. **Official compose files are installed unchanged.** No rewriting of `/DATA` or `$AppID`. Hearth already injects `AppID`, `PUID`, `PGID`, and `TZ` into the compose environment (`crates/hearthd/src/main.rs`, `compose`).
6. **The merged pool's default mount is `/DATA`.** That is the mount point in the LocalStorage OpenAPI examples and the bind path in `CasaOS-AppManagement` `common/fixtures/sample.docker-compose.yaml`. An official app file only works if that path exists.
7. **Samba shares are not world-writable as root.** CasaOS writes `force user = root`, `guest ok = Yes`, and `create mask = 0777` (`CasaOS` `service/shares.go`). Hearth will not copy that. A share is writable by the Hearth service user, guest access is off unless the admin turns it on for that share, and the generated file is a drop-in included from the distro's `smb.conf`.
8. **Store archives are unpacked in Rust, not by shelling out to `unzip`.** A zip can contain `../` paths. The `zip` crate is the one new dependency this plan adds, justified there and nowhere else until a later phase finds a real gap. HTTP downloads use `ureq`, which `crates/kit` already uses for notifications.
9. **Accounts are additional admins, not roles.** CasaOS-UserService exposes register, login, profile, password, avatar, and delete (`route/v1.go`). It does not expose roles. Hearth grows the same shape. `crates/kit` keeps the session cookie, Argon2, and lockout, and grows a way to hash and check a password that is not the single global hash, so Beacon's one-admin login stays as it is.
10. **Remote access stays an external reverse proxy or VPN.** CasaOS proxies ZeroTier at `/v1/zt/*` (`route/v1.go`). Embedding ZeroTier, or a ZimaClient-style tunnel, is a second product. The installer documents a reverse proxy and does not open port 80.
11. **English catalog text.** `Meta::parse` already prefers `en_us`, `en_US`, `en_GB`, then `custom` (`crates/hearthd/src/apps.rs`). The UI is not translated in this plan.
12. **The dashboard does not grow a widget editor.** CasaOS's "widgets" are the resource tiles and the app grid. Hearth's Home already shows CPU, memory, disks, network, temperature, alerts, pins, and history (`README.md`, `crates/web/src/home.rs`, `crates/web/src/lib.rs`). New facts (a USB disk, a share, an update) appear on those existing surfaces.
13. **Destructive disk actions are their own phase and require the admin to type the device name.** Mounting an existing filesystem comes first. Creating a mergerfs pool comes next. Formatting a partition comes last, and never as part of another change.
14. **Real Docker is a gate, not a follow-up.** Hearth has only run against `fake-docker` (`README.md` Status). Phase 0 lands a real-Docker check before any install-path change. Later phases that talk to Docker, mount, or Samba extend that check when the tool is present, and skip with an explicit message when it is not.

## How Hearth maps onto CasaOS today

Status words: **Have**, **Partial**, **Missing**.

Hearth's own "Not built" list (`README.md`) is the start: several servers in one UI, more users and roles, two-factor login, a reverse proxy with HTTPS, scheduled backups and one-click restore, VMs, RAID or ZFS, network shares. Of those, this plan takes up users (without roles), network shares, and the installer/self-update work that list does not mention. The rest stay out, as [Scope](#scope) says.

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
| Backup of an app's folder | v1 `ArchiveContainer` | **Partial.** `Backup` tars the stack folder while the app is stopped (`ops::backup`). Restore is the manual `tar` command in the README. No schedule and no one-click restore (README "Not built") |
| Service-level `x-casaos` ports, volumes, env descriptions | Present on current store files (the Syncthing fixture). The v2 spec says the build strips them | **Missing**, on purpose. The admin edits the compose text. See decision 4 |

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
| Share link | Documented for ZimaOS (`ZimaDocs` `source/zimaos/share-via-link.md`). CasaOS's share path is Samba plus CasaConnect | **Missing** |
| Cloud drives (Dropbox, Google Drive, OneDrive) | `GET/DELETE /v1/cloud`, `GET /v1/driver`. The wiki checklist names those three. The installer does not install rclone; CasaOS expects it for cloud mounts (Arch wiki page lists rclone as a dependency the packager added) | **Missing** |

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
| Accounts | UserService `route/v1.go`: register, login, refresh, list usernames, profile, password, avatar, per-user key/value, delete | **Partial.** One admin password, Argon2, 30-day sessions, five-failure lockout, setup code from another machine (`crates/kit/src/auth.rs`). No second user |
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
| Architectures | Script maps `x86-64` to `amd64`, `aarch64` to `arm64`, `armv7` to `arm-7`, `riscv64` to `riscv64`. README "Hardware Compatibility" lists amd64, arm64, armv7 | **Missing** as a packaged install. The Rust workspace builds on the host's architecture |
| Distros the script accepts | Official: Debian 12, Ubuntu Server 20.04, Raspberry Pi OS (`CasaOS` `README.md`). Script's tested set is `debian`, `ubuntu`, `raspbian`. OpenWrt and Alpine abort. Anything else warns and asks. Community notes name Elementary, Armbian, Arch | **Missing** |
| Dependencies the script installs | `curl`, `smartmontools`, `parted`, `ntfs-3g`, `net-tools`, `whiptail`, `udevil`, `samba`, `cifs-utils`, and Docker from `get.docker.com` if missing. Refuses Docker older than 20. Refuses under 400 MB RAM. Warns under 5 GB free on `/` | **Missing** |
| Self-update of the manager | `GET /v1/sys/version/check` against `https://api.casaos.io/casaos-api/version`, `POST /v1/sys/update`, or `curl -fsSL https://get.casaos.io/update \| sudo bash` | **Missing.** Settings shows the crate version (`crates/web/src/settings.rs`). App-image updates are a different feature and already exist |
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

`store::check_compose` requires valid YAML and a non-empty `services` map. That stays. It does not run `docker compose config`; phase 0's real Docker check does, for the files the phases install.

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

`check-server.py` drives `hearthd` against `fake-docker`. `check-web.py` drives the page in headless Firefox. New behavior extends those scripts rather than adding a third harness, except the real-Docker script in phase 0, which `fake-docker` cannot stand in for.

### Phase 0 — Real Docker on the path Hearth already has

**Scope.** Prove the current install, start, stop, logs, update check, backup, and remove against a real `docker` and the compose plugin. No new product behavior.

**Files.** `scripts/check-docker.py`. A short note in `README.md` under "Check it".

**Contract.** The script builds `hearthd` if needed, skips with exit 0 and the sentence "docker not available" when `docker info` fails, and otherwise installs a tiny compose file (one published port, one bind under a temp directory) through the running server's WebSocket, the same `ClientMsg` values `check-server.py` already sends. It then checks the container with `docker ps`, reads a log line, stops the app, and removes it. It does not pull the whole catalog.

**Reuse.** The existing client messages and `fake-docker`'s sibling, the real binary. No new crate.

**Risks.** A laptop without Docker, or a CI image without it, must stay green. The script's skip path is the mitigation. A pull from Docker Hub can fail offline; the update-check assertion allows "registry unreachable" as a recorded skip of that one assertion, and still fails if `compose up` itself fails.

**Tests.** `python3 scripts/check-docker.py` on a machine with Docker. `check-server.py` stays the everyday check and must still pass.

### Phase 1 — Identity and the `x-casaos` fields install needs

**Scope.** Parse the fields the matrix marks as needed for install and for opening the app. Do not download stores yet.

**Files.** `crates/hearthd/src/apps.rs` (`Meta`), `crates/hearthd/src/store.rs`, `crates/proto/src/lib.rs` (`StoreApp`, `App`), `crates/web/src/store.rs`, `crates/web/src/app.rs`. A fixture copied from `CasaOS-AppManagement` `common/fixtures/sample.docker-compose.yaml` under `crates/hearthd/tests/fixtures/`, trimmed only if the license header requires a pointer back at the CasaOS Apache-2.0 file.

**Contract.** `Meta` gains `store_id`, `main`, `index`, `scheme`, `architectures`, `version`, `tips`. `StoreApp.id` becomes the compose `name` when `valid_id` accepts it, else the folder name. `StoreApp.store_id` is `x-casaos.id` when present. Opening an app uses `scheme`, `port_map`, and `index`. Missing `scheme` stays `http`. An architecture list that excludes the host marks the entry uninstalled-and-unavailable; it does not hide it, so the admin can see why.

**Reuse.** `serde_yaml_ng`, already the parser. Locale selection stays the `english()` helper.

**Risks.** Bundled folder names and compose `name` values already match (`name: jellyfin` in the Jellyfin file). A fixture test locks that. Bumping `VERSION` forces the page and the server to move together; `check-web.py` and `check-server.py` both start a fresh pair, so they catch a skew.

**Tests.** Unit tests in `apps.rs` and `store.rs` on the official-shaped fixture and on the bundled catalog. Extend `check-server.py`'s catalog assertions for `store_id` and the open URL. `check-web.py` opens one app and checks the link.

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

**Tests.** Extend `check-server.py` with a source whose compose binds `$AppID` under the temp data root, and with a compose that binds a path that does not exist outside that root, which must be refused and not written. `check-docker.py` installs the data-root file with real Docker and checks the bind directory was created and the container is running. This is the first phase whose merge requires a machine where `check-docker.py` does not skip.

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

**Tests.** `check-server.py` with two copies of a tiny store, the second changing the image tag. `fake-docker` already tracks outdated images; the store-file case does not need it. `check-docker.py` updates the tiny file's tag against a local image, so it does not depend on Docker Hub.

### Phase 6 — Adopt a CasaOS app directory

**Scope.** The migration command in [Migration](#migration-from-an-existing-casaos-install). No UI yet beyond a report on stdout. The UI can come after the command has been run against a fixture.

**Files.** `crates/hearthd/src/adopt.rs`, `main.rs` (`--import-casaos`, `--apply`, `--adopt-in-place`).

**Contract.** As the migration section. Exit code 0 when the report is clean, 1 when any app was skipped.

**Reuse.** `Meta::parse`, `valid_id`, phase 3's bind check.

**Risks.** Adopting a running project's files and then changing them. `--apply` is a separate invocation so a dry run cannot start containers. The command refuses to run when `--demo` is set.

**Tests.** A fixture tree shaped like `/var/lib/casaos/apps` plus an `app-management.conf`. Cargo test runs the dry run. `check-docker.py` adopts a stack that is already `compose up`'d under the same project name and checks Hearth lists it as managed without recreating the container (the container id stays the same).

### Phase 7 — File manager gaps

**Scope.** Copy, move, write a text file, download a selection as a zip, and a signed download link. Still confined to `--files`.

**Files.** `crates/hearthd/src/files.rs`, `crates/web/src/files.rs`, `crates/hearthd/src/db.rs` for share tokens.

**Contract.** `Action` gains `Copy { from, to }` and `Move { from, to }`. `GET/PUT /api/files/text?path=` reads and writes a file under 1 MiB. `POST /api/files/archive` with a list of paths returns a zip built with the phase 2 `zip` crate. `POST /api/files/share` returns a URL with a random token, a name, and an expiry the admin sets (1 day default, 7 days max). `GET /s/<token>` serves that one file or a zip of that one folder, without a session, and only that path. Tokens are stored hashed, the same way session tokens are (`crates/kit/src/auth.rs`).

**Reuse.** `files::resolve` for every path, including the token's stored path, checked again at download time so a token dies if the file is gone. `zip` from phase 2.

**Risks.** A token is a capability. The UI shows the expiry and a revoke button. Tokens are not created for a path outside the root, because `resolve` runs before insert. CasaConnect's peer rendezvous is not built; a link is the share this phase delivers.

**Tests.** `check-server.py` copies, moves, writes, zips, creates a link, downloads it without a cookie, and checks a `../` path inside the archive request is refused. `check-web.py` creates a folder, uploads, and downloads.

### Phase 8 — Disks, mount, USB

**Scope.** List free disks. Mount and unmount a filesystem that already has a type. Toggle USB auto-mount. No formatting and no mergerfs yet.

**Files.** New `crates/hearthd/src/disks.rs`. `crates/hearthd/src/host.rs` keeps the usage numbers. `crates/proto/src/lib.rs` gains `BlockDev`. `crates/web/src/lib.rs` storage section. `main.rs` flags `--allow-mount`.

**Contract.** `--allow-mount` is off by default, same pattern as `--allow-power`. When on, `hearthd` may run `findmnt --json`, `lsblk --json`, `mount`, and `umount`. Mount sources must be a `/dev/` node `lsblk` reported. Mount points must be empty directories under `/mnt/hearth` or the existing `/DATA` children. USB auto-mount shells out to `udevil` and `devmon` when they exist, because that is what CasaOS's installer configures, and writes a systemd drop-in only to enable `devmon@<hearth user>`. When `udevil` is absent the toggle returns a clear error naming the package, and does not grow a udev daemon.

**Reuse.** `sysinfo` for the live usage tiles. `findmnt` and `lsblk` are util-linux, already on the distros CasaOS supports. No new crate.

**Why not a Rust mount library.** The kernel mount API needs `CAP_SYS_ADMIN` and a careful flag set. The `mount` binary is what the host's fstab and CasaOS already use (`CasaOS-LocalStorage` talks about mount records; the installer uses udevil). Hearth stays a caller.

**Risks.** Unmounting `/` or `/DATA` while apps are running. The unmount call refuses the mount point `/`, the stacks directory, and `--data-root` while any managed app is running. A PATH shim in tests replaces `lsblk`, `findmnt`, `mount`, and `umount` so `check-server.py` never touches the developer's disks.

**Tests.** Unit tests parse recorded `lsblk --json` and `findmnt --json` fixtures. `check-server.py` runs with the shim and checks a fake USB disk appears and that unmount of `/` is refused. `check-docker.py` is unchanged. A note in the phase PR says a real USB stick is a manual check, not CI.

### Phase 9 — Mergerfs pool

**Scope.** Combine mounted filesystems into one directory at `--data-root` (default `/DATA`) using the `mergerfs` binary and the options from the LocalStorage OpenAPI `Mount` example.

**Files.** `crates/hearthd/src/disks.rs`, the storage section of `crates/web/src/lib.rs`.

**Contract.** `ClientMsg::SetPool { members: Vec<String> }`. Members are mount points phase 8 already mounted. Hearth writes a systemd mount unit `mnt-hearth-pool.mount` (or `DATA.mount` when the point is `/DATA`) so the pool returns at boot, and runs `systemctl start` on it. Removing a member is refused while any compose file under the stacks directory binds a path on the pool; the error names the apps.

**Reuse.** systemd, which phase 12 also uses for `hearthd` itself. The `mergerfs` package is a host dependency the installer (phase 12) pulls in, not a crate.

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

**Contract.** Shares are rows in SQLite. Saving regenerates `/etc/samba/hearth.conf` and ensures `smb.conf` has `include = /etc/samba/hearth.conf`. The generated stanza sets `path`, `read only = no`, `guest ok` from the row, `valid users` to the Hearth service user, and does not set `force user`. Reloading is `smbcontrol all reload-config`. A remote share is `mount -t cifs` with credentials in a file under the Hearth data directory, mode `0600`, not in the compose file and not in the SQLite row (the row stores the path of the credentials file).

**Reuse.** The system's Samba. Hearth does not embed an SMB server. Fruit options from CasaOS's `InitSambaConfig` (`min protocol = SMB2`, the `fruit:` lines) are written once into a `[global]` snippet if the admin turns on "Mac clients", because they are part of the CasaOS-generated config, not a new protocol.

**Risks.** Replacing a distro's `smb.conf`. Hearth only adds an include line, and refuses to start if `smb.conf` is not writable, telling the admin the line to add. Existing `smb.casa.conf` is left untouched until the migration import in phase 6's follow-up inside this PR: read `path =` lines, insert share rows, and stop. The include file changes only when the admin saves.

**Tests.** Unit test the generated stanza against a golden string that includes `valid users` and excludes `force user`. `check-server.py` with `smbcontrol` and `mount` shimmed. When `smbd` is actually installed, `check-docker.py`'s sibling `check-samba.py` creates a share and reads it back with `smbclient`; otherwise it skips with a sentence.

### Phase 12 — Accounts

**Scope.** More than one person can log in. Each is an admin. No roles, no per-app ACLs.

**Files.** `crates/kit/src/auth.rs` (hash and check a password given a hash, so the one-global-hash Beacon path stays). `crates/hearthd/src/db.rs` table `users`. `crates/web/src/settings.rs`.

**Contract.** The first password becomes the first user, as today's first-run flow. Settings can add a user with a name and a password of at least 8 characters, and can remove a user who is not the last one. Sessions stay the kit session table, with the user id stored beside the token. Samba `valid users` in phase 11 stays the service account; per-person SMB passwords are not this phase (CasaOS shares are not per-user either: `shares.go` selects `anonymous, path, id`).

**Reuse.** Argon2 and the lockout in `auth.rs`. Beacon's routes keep calling the single-hash helpers, so Beacon's behavior does not change.

**Risks.** A kit change that breaks Beacon's login. The phase runs `check-net-server.py` and `check-net-web.py`.

**Tests.** `check-server.py`: second user logs in, wrong password locks, the last user cannot be deleted. Existing first-run assertions stay.

### Phase 13 — Installer, systemd, uninstall, self-update

**Scope.** The packaging half of "runs on an existing Linux".

**Files.** `scripts/install.sh`, `scripts/uninstall.sh`, `scripts/hearthd.service`, `crates/hearthd/src/update.rs`, settings UI, `README.md` "Build and run".

**Contract.**

- `install.sh` checks it is Linux, maps architecture the way `casaos.sh` `Check_Arch` does, and continues without a prompt on Debian, Ubuntu, and Raspberry Pi OS. Other distros print the warning and continue only with `--yes`. OpenWrt aborts. The script installs Docker if `docker` is missing, using Docker's own install script, and refuses a Docker older than 20.
- It creates system user `hearth`, in group `docker`, home `/var/lib/hearth`.
- It installs the release tarball's `hearthd` to `/usr/local/bin/hearthd` and the web assets to `/usr/local/share/hearth/web`.
- The unit is `Type=simple`, `User=hearth`, `Restart=always`, `ExecStart=/usr/local/bin/hearthd --bind 0.0.0.0:8787 --data /var/lib/hearth --web /usr/local/share/hearth/web`. Terminal, files, power, and mount stay off. The admin turns them on by editing the unit, which the script prints.
- Packages pulled in now: `smartmontools`. `samba`, `cifs-utils`, `udevil`, `mergerfs`, and `ntfs-3g` are installed when the matching phase has landed; until then the script does not install them.
- `uninstall.sh` disables and stops the unit, removes the binary, the unit, and the web assets, and leaves `/var/lib/hearth` and `/DATA` in place. `--purge` deletes `/var/lib/hearth` and refuses to delete `/DATA`.
- Self-update: `GET` the GitHub releases API for this repository, compare the tag with `CARGO_PKG_VERSION`, and show "update ready" in Settings. Apply downloads the tarball for the running architecture, checks a sha256 published next to it, swaps the binary and web assets into place, and restarts the unit. Apply is refused when the process was not started by systemd, because there is no unit to restart and a swapped binary would not be the one running.

**Reuse.** The release tarball is the same artifact `cargo build --release` plus `scripts/build-web.sh` already produce. No new updater framework.

**Risks.** A bad download replacing a good binary. The swap is write-to-temp, checksum, `rename` over the binary, and the previous binary is kept as `hearthd.prev` so the unit can be pointed back by hand. A checksum mismatch deletes the temp file and does not restart.

**Tests.** `install.sh --print-unit` prints the unit and the architecture and does not touch the system; a cargo-free shell test diffs it against `scripts/hearthd.service`. `check-server.py` points self-update at a local fake release server, feeds a bad checksum and a good one, and asserts only the good one reports ready to apply. The test does not exec the restart. `check-docker.py` is unchanged.

### Phase 14 — Cloud drives through rclone

**Scope.** Show remotes `rclone` already has, and mount or unmount one under `/mnt/hearth/cloud/<name>`. Last, because CasaOS's cloud UI is a thin list over an external tool and the routes are only list and unmount.

**Files.** `crates/hearthd/src/disks.rs` or a short `cloud.rs`. Files page lists the mount next to local folders when `--files` contains it, or as a separate root the files page can switch to.

**Contract.** `rclone listremotes` and `rclone mount` / `fusermount -u`. No OAuth UI in Hearth. Configuring a remote stays `rclone config` on the host, which is the tool CasaOS depends on. When `rclone` is absent, the page says so.

**Reuse.** rclone. No Dropbox, Google, or OneDrive SDK.

**Risks.** A FUSE mount that outlives `hearthd`. The mount is a systemd user service `rclone-<name>.service` so it is not a child process Hearth can lose track of.

**Tests.** Shim `rclone` that prints two remotes. `check-server.py` lists them. A real mount is manual.

## What this plan will not regress

These are Hearth's, they are tested, and no phase replaces them with the CasaOS equivalent:

- The compose file is shown before it is written, and a failed install keeps it (`ops::install`, `check-server.py`).
- Secrets in container environment are masked (`docker.rs`).
- The file browser cannot leave its root (`files::resolve`).
- Terminal and power stay opt-in flags.
- `fake-docker` remains the default test double. Real Docker is additional.
- `crates/kit`, `crates/ui`, and `crates/proto` stay shared with Beacon. Phases that touch `kit` re-run Beacon's checks. `proto::net` is Beacon's and these phases do not change it.
- Alerts and ntfy (`crates/kit/src/notify.rs`). CasaOS's in-UI notify log is already covered by Hearth's event list.

## Dependencies the phases add

| Crate or host tool | Phase | Why it is added | Why an existing piece is not enough |
| --- | --- | --- | --- |
| `zip` | 2, also used by 7 | Unpack a store and build a download archive, rejecting paths that escape the destination | No zip helper in the workspace. `unzip` on PATH is the path-traversal bug |
| `ureq` | 2 | Download a store zip | Already used by `crates/kit/src/notify.rs`. Not re-exported, so `hearthd` depends on it directly rather than growing a second HTTP stack |
| `findmnt`, `lsblk`, `mount`, `umount` | 8 | Block devices and mounts | `sysinfo` reports usage of mounted filesystems. It does not mount them |
| `udevil`, `devmon` | 8 | USB auto-mount | CasaOS's installer already uses them. A private udev agent is a second daemon |
| `mergerfs` | 9 | The pool CasaOS calls merge storage | Reimplementing FUSE is the kind of new system this plan is avoiding |
| `mkfs.ext4` | 10 | Format one empty partition | Already on the target distros |
| `samba`, `smbcontrol`, `mount.cifs` | 11 | Shares | An embedded SMB server would be a new network service |
| `rclone` | 14 | Cloud remotes | Three vendor SDKs, each with its own OAuth, for a list-and-mount screen |

No other crate is added. In particular: no Docker SDK, no Samba library, no YAML merge library, no template engine for the systemd unit (the unit file is checked in).

## Open questions

1. **Bind address of the installed unit.** The draft unit listens on `0.0.0.0:8787`, which is reachable on the LAN and is not port 80. CasaOS grabs port 80. Should the installer stay on 8787, or take 80 when it is free?
2. **armv7 and riscv64.** CasaOS's script builds both. The first Hearth installer can ship amd64 and arm64 only, which covers the machines the CasaOS README marks as tested (PC, NUC, Pi 4 and later). Do you want armv7 and riscv64 release artifacts in phase 13, or later?
3. **Share links without a login.** Phase 7's token URL works without a session, for one path, until it expires. Should a link instead require the recipient to have a Hearth account?
4. **Second users and Samba.** Phase 12's extra users are admins of the UI. Samba stays the service account. Do you want each Hearth user to be a Samba user as well, in a later phase?
5. **CI has no Docker today.** Phase 0 skips when `docker info` fails, and phases 3 and 6 are not done until someone has run `check-docker.py` on a machine where it did not skip. Is that machine this project's CI, or a manual run you accept on the pull request?
6. **Cloud phase.** Phase 14 mounts remotes that `rclone config` already created. Do you want Hearth to grow the OAuth screens for Dropbox, Google Drive, and OneDrive, or is the host's rclone config enough?
7. **Scheduled backups.** CasaOS's routes expose an archive action, which Hearth already matches with `Backup`. The README's "scheduled backups and one-click restore" is not a CasaOS feature I could find in the route tables. Should a later phase add a schedule, or does it stay on the "Not built" list?
8. **Self-update channel.** Phase 13 reads GitHub releases of this repository and waits for a checksum file beside the tarball. Is GitHub the channel you want, and should pre-releases be offered or ignored?

## Suggested order

0, 1, 2, 2b, 3, then 0's real-Docker check must be green before 4, 5, and 6. File work (7) can proceed in parallel with 4–6 because it does not share files with install except `zip`. Disks (8, 9, 10) wait until phase 3 has settled `--data-root`. Samba (11) waits on 8. Accounts (12) wait on nothing functional but should land before the installer so the unit's first-run password flow is the final one. Installer (13) is last among the core phases so it packages the flags the earlier phases added. Cloud (14) is after the installer only because it is optional.

The largest gaps, in the order a CasaOS user would hit them, are: Hearth has never talked to a real Docker daemon; it cannot add a store URL or install that store's compose file unchanged; it cannot mount disks, build a mergerfs pool, or share a folder; the file manager cannot copy, edit, or share; there is one user; and there is no installer, systemd unit, or self-update.
