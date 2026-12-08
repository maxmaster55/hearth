# Security policy

Hearth runs with root-level access to the machine it manages, so security
reports are welcome and taken seriously.

## Reporting a vulnerability

Please report privately through GitHub:
**[Report a vulnerability](https://github.com/maxmaster55/hearth/security/advisories/new)**
(Security tab → *Report a vulnerability*). Do not open a public issue.

Include what you found, how to reproduce it, and the version or commit.
You should get a reply within a week. Once a fix is released, the advisory
is published with credit to you unless you prefer otherwise.

## Supported versions

Only the latest release and `main` get security fixes.

## Scope and deployment advice

- The web UI and the API (see [docs/api.md](docs/api.md)) are meant for a
  trusted LAN. Reach them from elsewhere through a VPN or an HTTPS reverse
  proxy, never by forwarding the port.
- Auth bypass, command or config-file injection, path traversal, CSRF and
  session handling are all in scope.
