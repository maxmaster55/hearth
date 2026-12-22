# The Hearth agent

The Agent page is a chat with an agent that looks after this one server. The
agent runs in [Hermes](https://hermes-agent.nousresearch.com/docs), as a
profile with a single tool. `hearthd` passes messages on and keeps the key.

    browser -> hearthd (login) -> relay -> Hermes profile hearth-agent -> server_run -> ssh server

## What it may do

- **Look** without asking. Commands run in a systemd sandbox as the user
  `hearth-agent`: read-only file system, no homes, no app data, no network,
  no Docker socket, no root. `docker ps`, `logs`, `stats` and a few more
  read-only questions run outside it, without a shell.
- **Change** only after a yes. The page shows the exact command; `Allow once`
  is the only yes there is. It then runs as root. No answer in five minutes
  is a no. SSH keys, the tailnet and the LAN are out of reach by default, but
  a command you approve is root: read it first.

It has no other tool: no web, files, memory, messages or other machines.
Logs it reads go to the model provider the profile names.

## Setting it up

1. On the server: `useradd --system --no-create-home --shell /usr/sbin/nologin hearth-agent`.
   Copy `relay/hearth-agent.conf` to `/etc/dbus-1/system.d/` and reload `dbus`.
   Hermes needs an ssh host called `server` that can use `sudo` there.
2. In Hermes: `hermes profile create hearth-agent --no-skills --no-credentials`.
   Copy `profile/config.yaml` and `profile/SOUL.md` into the profile, and
   `plugin/` to its `plugins/hearth-server`. Put a random `API_SERVER_KEY` in
   its `.env`. Leave `approvals.mode` at `manual`; the tool refuses changes
   under any other.
3. When Hermes is in a container, its API listens on the container's own
   loopback. `relay/` joins the two: copy `relay.py` to
   `/usr/local/share/hearth/agent/`, the units to `/etc/systemd/system/`, and
   enable `hearth-agent.socket`.
4. Give the key to `hearthd` in a file only it can read, and start it with
   `--agent-url http://127.0.0.1:8651/p/hearth-agent --agent-key-file FILE`.

Checks: `python3 scripts/check-agent.py` for the tool, `check-server.py` and
`check-web.py --only agent` for the rest, against `scripts/fake-hermes.py`.
