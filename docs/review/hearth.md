# Hearth security and bug review (2026-12)

Scope: everything network-facing first — auth and sessions, HTTP and
WebSocket handlers, file paths, command and config-file generation, the
privileged helper — then the rest. Each finding was confirmed by reading the
code again and, where practical, a failing test before the fix.

Checked and found sound: Argon2 passwords and hashed session tokens; Origin
vs Host check on every request (CSRF); names and values written into
generated config files (dnsmasq, hostapd, smb.conf, rclone, nginx) are
validated against line breaks and control characters; ping/trace targets
are validated DNS names or IPs; file API paths refuse `..` and symlinks
that lead outside the root; commands are built as argument lists, never
through a shell string.

## High and medium (fixed)

| ID | Where | Problem | Status |
|----|-------|---------|--------|
| H1 | `crates/hearthd/src/term.rs` | `/ws/term` checked the session only at upgrade: after a logout, password change or removed account an open terminal kept a **root shell on the host**. | Fixed in #31: re-check on every frame and every 5 s; `check-server.py` test fails on old code. |
| M1 | `crates/beacond/src/ws.rs` | Same as Beacon M1 in the bundled Beacon copy. | Fixed in #31. |

## Low (open, tracked in one issue)

| ID | Where | Problem |
|----|-------|---------|
| L1 | `kit/src/auth.rs` | The login lockout (5 failures → 60 s) is global, not per client: anyone on the LAN can keep the owner from logging in by failing logins. Per-IP buckets would fix it, but behind a proxy every client shares one address. |
| L2 | `*d/src/main.rs` | The daemon speaks plain HTTP. Documented: use a VPN or HTTPS proxy off the LAN; cookies are `HttpOnly; SameSite=Strict` but not `Secure`. |
| L3 | `kit/src/auth.rs` | Bearer tokens share the 30-day session lifetime and cannot be listed or revoked one at a time (only by logout or password change). |
| L4 | `crates/hearth-priv` | Five `check.rs` tests fail when `TMPDIR` is not under `/tmp` (they create folders that must be inside an allowed root). Documented in CONTRIBUTING. |
| L5 | `scripts/check-server.py` | Two root-fallback checks (busybox-as-root folder create / backup) time out without Docker and root; they fail before and after #31. |
