# Hearth remote-management API

`hearthd` serves its web UI and its API from one HTTP port. A remote client
(the Android app, a script) uses the same API the page uses: JSON endpoints
for logging in and for files, and one WebSocket that carries every reading
and every app/storage/settings change.

The types are defined in Rust in `crates/proto/src/lib.rs` (`ServerMsg`,
`ClientMsg`, `Snapshot`, `App`, `Storage`, ...). That file is the source of
truth; this page says how to reach it.

## Base URL

- Installed with `scripts/install.sh`: `http://<server>:80`, or
  `http://<server>:8787` when port 80 was taken at install time.
- Run by hand: `127.0.0.1:8787` by default (`--bind ADDR`).
- Plain HTTP. Use HTTPS through a reverse proxy, or a VPN, off the LAN.
- `hearthd --demo` serves a simulated Docker, good for building a client.

## Authentication

Named accounts, each with an Argon2-hashed password. Every account can do
everything (there are no roles). A login makes a session: a random 256-bit
token, valid 30 days. Only its SHA-256 is stored.

A session can be presented two ways, and both are the same session:

| Client  | How                                                 |
|---------|-----------------------------------------------------|
| Browser | `hearth_session` cookie (HttpOnly, SameSite=Strict) |
| App     | `Authorization: Bearer <token>` header              |

An app gets the token by adding `"token": true` to the login (or setup)
body; the reply then carries it. If a request has an `Authorization: Bearer`
header, only that is checked, never the cookie.

Rules that apply to every request:

- If an `Origin` header is present it must match `Host` (or the first
  `X-Forwarded-Host`), else `403`. Native apps send no `Origin`.
- Five wrong passwords lock logins for 60 seconds (`429`).
- Errors are JSON: `{"error": "text for a person"}`.
- Changing a password ends that account's other sessions, bearer tokens
  included. Removing an account ends its sessions.

### `GET /api/session`

No auth.

```json
{ "setup": false, "needs_code": false, "authed": true }
```

- `setup`: no account yet; call `/api/setup`.
- `needs_code`: setup from anywhere but the machine itself needs the 6-digit
  setup code `hearthd` prints to its log (`journalctl -u hearthd`).
- `authed`: the request carried a live session (cookie or bearer).

### `POST /api/setup`

Creates the first account. Only while there is none (`409` after).

```json
{ "name": "max", "password": "at least 8 chars", "code": "123456", "token": true }
```

Reply as for login.

### `POST /api/login`

```json
{ "name": "max", "password": "...", "token": true }
```

`name` may be empty when there is one unnamed account. `200`:

```json
{ "ok": true, "token": "64 hex chars", "expires_in": 2592000 }
```

`token` and `expires_in` (seconds) are only there when `"token": true` was
sent. A `Set-Cookie` is sent either way; an app can ignore it.
`401` wrong name/password, `429` locked out.

### `POST /api/logout`

Ends the session the request carries. Always `{"ok": true}`.

### `POST /api/password`

Auth required. `{ "current": "...", "new": "..." }`

## The WebSocket: `GET /ws`

Auth required on the upgrade request (`401` otherwise); the session is
checked again before each message is sent, so a logout or password change
closes it. Text frames, one JSON object each, tagged by `"type"` in
snake_case.

On connect the server sends `hello`, then `snapshot` every couple of seconds:

```json
{"type":"hello","version":14,"demo":false,"events":[...],
 "caps":{"terminal":false,"files":true,"power":false,"mount":true},
 "app_domain":"","notify_url":"","jobs":[...]}
```

`version` is `proto::VERSION`; it goes up whenever a message changes shape.
`caps` says which optional features the server was started with
(`--allow-terminal`, `--files DIR`, `--allow-power`, mounting).

While a disk, pool or share change waits for `keep_storage`, a `storage` follows
the first `snapshot`.

`snapshot`: `host, uptime_secs, cpu, cores, temp_c, mem_used, mem_total,
disks[], net_down, net_up, apps[], alerts[]`. Each app: `id, name, category,
icon, state, port, scheme, index, engine, containers[], stack, managed,
update, cpu, mem, pinned`. Each alert: `key, level` (`info`/`warn`/`critical`),
`text, since, dismissed`. A dismissed alert is still true, but was put away: a
client hides it, and nothing is pushed about it until it gets worse, or goes
away for an hour and happens again. One that was not dismissed and comes back
within the hour is in the list again, but is an `event` and pushed only when it
is worse than before, or once it has lasted for five minutes. What is known
outlives a restart. That a problem ended is an `event`, and is pushed when it
was `critical`.

### Server → client (`ServerMsg`)

| `type`            | Fields                                          |
|-------------------|-------------------------------------------------|
| `hello`           | see above                                       |
| `snapshot`        | see above                                       |
| `event`           | `time, app, text`                               |
| `error`           | `text` — the last command was refused           |
| `notice`          | `text` — the last command worked                |
| `app_detail`      | `id, containers[], compose_path` (while watched)|
| `log`             | `id, lines[]` (while watched)                   |
| `job`             | `id, title, state` (`running`/`done`/`failed`), `line, quiet` |
| `history`         | `range` (`hour`/`day`/`week`), `points[]`       |
| `store`           | `apps[], sources[]`                             |
| `offer`           | `app, version, developer, links[], screenshots[], architectures[], setup` |
| `no_offer`        | `id, text`: that app is in no store             |
| `setup`           | `id, seq, text, path, services[], problem`      |
| `compose`         | `id, text, path`                                |
| `settings`        | `notify_url`                                    |
| `storage`         | disks, mounts, shares, pool                     |
| `accounts`        | `names[], samba`                                |
| `hearth_release`  | release/update info                             |
| `cloud`           | `rclone, drives[]`                              |
| `cloud_authorize` | `url` to open for an OAuth login                |
| `backups`         | `id, every, files[]`                            |
| `backup_copies`   | `to, folder, places[], problem, lost[]`         |

An `offer` is everything about one store app, and its `setup` what can be set
in its compose file: each of the `services` has `name, image`, `reach[]` (what
it can get at beyond its own folders and ports, one sentence each) and
`settings[]`: `key, kind` (`port`, `folder` or `variable`), `name, about,
value, fixed, web, note`, and, when the app cannot be installed with that
value, `problem` and maybe a value to use `instead`.

A `quiet` job is one Hearth started by itself, such as a scheduled backup. A
client shows it only while it runs: how it went is an alert, or on the page
it is about.

### Client → server (`ClientMsg`)

Apps: `set_app {id, running}`, `restart {id}`, `pin {id, pinned}`,
`watch {id|null}` (follow one app's detail and log), `update {id}`,
`update_all`, `check_updates`, `history {range}`, `remove {id, delete_data}`,
`clone_app {id, name}`.

Store/compose: `store`, `add_source {location}`, `remove_source {id}`,
`refresh_sources`, `offer {id}`, `setup {id, seq, text, changes}` (what the
changes make of the compose file `text`; changes nothing on the server, and
`seq` comes back in the answer), `get_compose {id, store}`,
`install {id, compose, changes?}`, `save_compose {id, text}`,
`preview_custom {name, text}`, `install_custom {name, text}`. A change is `{key, value}`, where `key` names a
setting. Only its value is rewritten: comments and the rest of the file stay.

Backups: `backup {id}`, `backups {id}`, `set_backup_schedule {id, every}`,
`restore {id, file, copy?}` (`copy` is the server folder of a backup that is
only in the second place), `backup_copies`, `set_backup_copies {to}` (a
place's `key`, or empty).

System: `power {action}` (`restart` or `shut_down`, needs `caps.power`),
`set_notify {url}`, `test_notify`, `dismiss_alerts {keys}`,
`restore_alerts {keys}`, `hearth_release`, `check_hearth`,
`update_hearth`.

Storage: `storage`, `mount {device, target}`, `unmount {target}`,
`keep_storage {keep}`, `set_usb_automount {on}`,
`format {device, confirm, target}`, `set_pool {members}`,
`save_share {previous, share, passwords}`, `remove_share {name}`,
`set_mac_clients {on}`, `import_casa_shares`,
`add_remote {source, target, username, password}`, `connect_remote {target}`,
`remove_remote {target}`.

Accounts: `accounts`, `add_account {name, password}`, `remove_account {name}`.

Cloud: `cloud`, `connect_cloud {provider, name, client_id, client_secret, origin}`,
`mount_cloud {name, mount}`, `remove_cloud {name}`.

Example: `{"type":"set_app","id":"jellyfin","running":false}`

## Terminal: `GET /ws/term?container=<id>`

Auth required, and only when started with `--allow-terminal` (`403`
otherwise). Empty `container` is a shell on the host. Binary frames carry
terminal bytes both ways; a text frame from the client resizes:
`{"cols":120,"rows":30}`.

## Files (only with `--files DIR`)

All need auth. `?place=cloud/<name>` selects a mounted cloud drive instead
of the shared folder. Paths are relative to the root; `..` and links that
lead outside are refused.

| Method & path                     | Params / body                        | Reply |
|-----------------------------------|--------------------------------------|-------|
| `GET /api/files`                  | `?path=`                             | `{path, root, entries:[{name,dir,size,modified}]}` |
| `POST /api/files`                 | `{"op":"mkdir","path"}` / `{"op":"rename"\|"copy","path"\|"paths","to"}` / `{"op":"delete","path"\|"paths"}` | `{ok}` |
| `GET /api/files/raw`              | `?path=`                             | file bytes |
| `POST /api/files/raw`             | `?path=` new file; body = bytes       | `{ok}` (`409` if it exists) |
| `GET /api/files/text`             | `?path=` (≤ 1 MiB)                   | `{text}` |
| `PUT /api/files/text`             | `?path=`, `{"text","new"}`           | `{ok}` |
| `GET /api/files/size`             | `?path=`                             | `{bytes, complete}` |
| `GET /api/files/search`           | `?q=&path=`                          | `{results:[{path,dir}], complete}` |
| `POST /api/files/archive`         | form `paths=<JSON list>`             | zip stream |
| `GET /api/files/share`            |                                      | `{shares:[{id,path,expires,write}]}` |
| `POST /api/files/share`           | `{"path","days"(1-7),"write"}`       | `{url:"/s/<token>", share}` |
| `DELETE /api/files/share`         | `?id=`                               | `{ok}` |

`/s/<token>` is a share link and needs no login: `GET` downloads (a folder
as a zip), `POST ?name=` adds a file when the link allows writing.

## Other

- `GET /api/cloud/{provider}/callback` — OAuth redirect target, used by the
  browser during `connect_cloud`.
- Everything else under `/` is the web UI (`--web DIR`).

## Example (curl)

```sh
T=$(curl -s http://server.lan/api/login -H 'content-type: application/json' \
      -d '{"name":"max","password":"…","token":true}' | jq -r .token)
curl -s -H "Authorization: Bearer $T" 'http://server.lan/api/files?path='
websocat -H "Authorization: Bearer $T" ws://server.lan/ws
```
