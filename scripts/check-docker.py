#!/usr/bin/env python3
"""Drive hearthd against a real container engine.

Usage, from the project root, after `cargo build -p hearthd`:

    python3 scripts/check-docker.py --docker-host unix:///var/run/docker.sock
    python3 scripts/check-docker.py --require --docker-host unix:///run/kiri/docker.sock

Installs a small catalog app through the same WebSocket messages as
check-server.py, on the engine selected by `--docker-host`. Checks container
inspect, stats, `logs --follow`, and a second app with `network_mode: host`,
then reads a log line, stops, starts, checks for updates, backs up and
removes. A file the container writes as root goes through backup and
restore with its owner, and remove-with-data deletes a folder only root may
enter: run as a user other than root (as hearth is), this exercises the
`busybox:1.36` container hearthd does that work in. The compose file publishes one TCP port and bind-mounts a folder
under the temp stacks directory. No GPU, no macvlan, no other mount type.

The projects are named `hearthcheck-<pid>` so a cleanup cannot remove someone
else's app. If that name is already on the engine, the script stops.

Skips (exit 0) when the engine is absent, so everyday CI without Docker still
passes. `--require` makes that skip a failure. Any other failure of
`docker version` (a TLS error, a client too new for the daemon) fails the run
even without `--require`. The image is pinned to `busybox:1.36`, which was
just pulled, so the update check only shows that a current image stays
unmarked. A registry that cannot be reached (DNS, timeout, or no route)
skips that one assertion; a failed `compose up` still fails the run.

Needs python3 and a `docker` CLI that can talk to the engine. The user running
it must be allowed to use that engine's socket.
"""

import argparse
import importlib.util
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
_spec = importlib.util.spec_from_file_location("check_server", os.path.join(ROOT, "scripts", "check-server.py"))
base = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(base)

IMAGE = "busybox:1.36"
# `docker logs --timestamps` puts this in front of every line. hearthd forwards it.
STAMP = re.compile(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z ")
# Sampling slack between hearthd's poll and ours. It must stay below the
# KiB-vs-kB gap (about 14 KiB at 600 KiB), or reading a binary unit as a
# decimal one would still pass.
MEM_SLACK = 4 * 1024


def give_up(args, reason):
    print(f"skip  engine {args.docker_host}  [{reason}]")
    if args.require:
        print("check-docker: --require is set, so a skip is a failure")
        sys.exit(1)
    sys.exit(0)


def docker_executable(path):
    if os.path.isabs(path):
        return path if os.path.isfile(path) and os.access(path, os.X_OK) else None
    return shutil.which(path)


def engine_env(host):
    env = os.environ.copy()
    # The flag is the engine under test. A context in the environment would
    # send the CLI somewhere else.
    env.pop("DOCKER_CONTEXT", None)
    env["DOCKER_HOST"] = host
    return env


def run_docker(docker, env, args, timeout=60):
    return subprocess.run([docker, *args], capture_output=True, text=True, env=env, timeout=timeout)


def last_line(text):
    lines = [line.strip() for line in (text or "").splitlines() if line.strip()]
    return lines[-1] if lines else ""


def absent_engine(err):
    """The daemon is not there. Anything else (TLS, a client the daemon
    refuses) is a real failure."""
    text = err.lower()
    return any(part in text for part in (
        "no such file or directory",
        "is the docker daemon running",
        "cannot connect to the docker daemon",
        "connection refused",
    ))


def unreachable(err):
    """DNS, a timeout, or no route. A refused connection or a TLS failure is
    the registry answering, and that fails the check."""
    text = err.lower()
    return any(part in text for part in (
        "timed out",
        "timeout",
        "no such host",
        "temporary failure in name resolution",
        "failed to resolve",
        "network is unreachable",
        "no route to host",
    ))


def bridge_compose(app_id, port):
    return f"""name: {app_id}
services:
  web:
    image: {IMAGE}
    command: ["sh", "-c", "echo hearth-probe-ready; while true; do echo hearth-probe-tick; sleep 2; done"]
    restart: unless-stopped
    ports:
      - "{port}:8080"
    environment:
      TZ: Africa/Cairo
      PROBE_TOKEN: secret-value
      EMPTY_TOKEN: ""
    volumes:
      - ./data:/data

x-casaos:
  title:
    en_us: Probe
  tagline:
    en_us: A tiny container for the engine check.
  category: Tools
  port_map: "{port}"
"""


def host_compose(app_id, data_root):
    # The bind is the official store's shape: `/DATA/AppData/$AppID/...`,
    # here under a data root of the check's own.
    return f"""name: {app_id}
services:
  web:
    image: {IMAGE}
    command: ["sh", "-c", "echo hearth-host-ready; sleep 3600"]
    network_mode: host
    restart: unless-stopped
    volumes:
      - {data_root}/AppData/$AppID/config:/config

x-casaos:
  title:
    en_us: Probe host
  tagline:
    en_us: A container on the host network.
  category: Tools
"""


def write_catalog(root, app_id, host_id, port, data_root):
    files = {}
    for folder, text in ((app_id, bridge_compose(app_id, port)), (host_id, host_compose(host_id, data_root))):
        dest = os.path.join(root, "Apps", folder)
        os.makedirs(dest)
        path = os.path.join(dest, "docker-compose.yml")
        with open(path, "w") as handle:
            handle.write(text)
        files[folder] = path
    return files


def server_up(port):
    try:
        socket.create_connection(("127.0.0.1", port), 0.3).close()
        return True
    except OSError:
        return False


def project_exists(docker, env, name):
    """True when `name` is already a Compose project. None means we could not
    tell, which is a failure: guessing would let a later `compose down` remove it."""
    listed = run_docker(docker, env, ["compose", "ls", "--all", "--format", "json"], timeout=30)
    if listed.returncode != 0:
        return None, last_line(listed.stderr) or "docker compose ls failed"
    try:
        rows = json.loads(listed.stdout or "[]")
    except ValueError:
        return None, "docker compose ls did not return JSON"
    if any(isinstance(row, dict) and row.get("Name") == name for row in rows):
        return True, None
    ps = run_docker(
        docker, env,
        ["ps", "--all", "--filter", f"label=com.docker.compose.project={name}", "--quiet"],
        timeout=30,
    )
    if ps.returncode != 0:
        return None, last_line(ps.stderr) or "docker ps failed"
    return bool(ps.stdout.strip()), None


def cross_check(container, raw):
    """Scalar inspect fields. Ports, mounts and env are asserted on their own."""
    name = (raw.get("Name") or "").lstrip("/")
    state = raw.get("State") or {}
    config = raw.get("Config") or {}
    policy = ((raw.get("HostConfig") or {}).get("RestartPolicy") or {}).get("Name") or ""
    problems = []
    if container["id"] != raw.get("Id"):
        problems.append("id")
    if container["name"] != name:
        problems.append(f"name {container['name']!r} != {name!r}")
    if container["image"] != (config.get("Image") or ""):
        problems.append(f"image {container['image']!r}")
    if container["state"] != (state.get("Status") or ""):
        problems.append(f"state {container['state']!r}")
    if container["restart_policy"] != policy:
        problems.append(f"restart {container['restart_policy']!r} != {policy!r}")
    if container["exit_code"] != state.get("ExitCode", 0):
        problems.append("exit_code")
    return not problems, "; ".join(problems)


def mem_bytes(text):
    """The used half of a `MemUsage` value, in bytes. Unknown units are None."""
    used = (text or "").split("/", 1)[0].strip()
    split = 0
    while split < len(used) and (used[split].isdigit() or used[split] == "."):
        split += 1
    if split == 0:
        return None
    try:
        number = float(used[:split])
    except ValueError:
        return None
    factor = {
        "B": 1,
        "kB": 1e3, "KB": 1e3,
        "MB": 1e6, "GB": 1e9, "TB": 1e12,
        "KiB": 1024, "MiB": 1024 ** 2, "GiB": 1024 ** 3, "TiB": 1024 ** 4,
    }.get(used[split:].strip())
    if factor is None:
        return None
    return int(number * factor)


def stamped(lines, marker):
    return any(STAMP.match(line) and marker in line for line in lines)


def compose_down(docker, env, project, path):
    if not path or not os.path.isfile(path):
        return
    try:
        subprocess.run(
            [docker, "compose", "--project-name", project, "--file", path, "down", "--remove-orphans"],
            cwd=os.path.dirname(path),
            capture_output=True,
            text=True,
            env=env,
            timeout=90,
        )
    except (OSError, subprocess.TimeoutExpired):
        pass


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    target = os.environ.get("CARGO_TARGET_DIR", os.path.join(ROOT, "target"))
    parser.add_argument("--docker-host", default="unix:///var/run/docker.sock")
    parser.add_argument("--require", action="store_true", help="exit non-zero when the engine is absent")
    parser.add_argument("--hearthd", default=os.path.join(target, "debug", "hearthd"))
    parser.add_argument("--docker", default="docker")
    args = parser.parse_args()

    if not os.path.exists(args.hearthd):
        sys.exit(f"check-docker: {args.hearthd} is missing; run cargo build -p hearthd")
    docker = docker_executable(args.docker)
    if not docker:
        give_up(args, f"{args.docker} is not installed")

    env = engine_env(args.docker_host)
    try:
        probed = run_docker(
            docker, env,
            ["version", "--format", "{{.Server.APIVersion}} {{.Server.Version}}"],
            timeout=15,
        )
    except subprocess.TimeoutExpired:
        base.check("engine answers", False, "docker version timed out")
        sys.exit(1)
    if probed.returncode != 0:
        err = last_line(probed.stderr) or last_line(probed.stdout) or "docker version failed"
        if absent_engine(err):
            give_up(args, err)
        base.check("engine answers", False, err)
        sys.exit(1)
    api, _, server = probed.stdout.strip().partition(" ")
    if not api:
        base.check("engine answers", False, "empty API version")
        sys.exit(1)
    # hearthd logs this line only after the API clears its own floor.
    base.check("engine answers", True, f"{args.docker_host} server {server or '?'} api {api}")

    app_id = f"hearthcheck-{os.getpid()}"
    host_id = f"{app_id}-host"
    for name in (app_id, host_id):
        exists, err = project_exists(docker, env, name)
        if err or exists:
            base.check("project name is free", False, err or f"{name} already exists; refusing to remove it")
            sys.exit(1)
    base.check("project name is free", True, f"{app_id} {host_id}")

    port = base.free_port()
    published = base.free_port("0.0.0.0")
    with tempfile.TemporaryDirectory() as tmp:
        catalog = os.path.join(tmp, "catalog")
        data = os.path.join(tmp, "data")
        data_root = os.path.join(tmp, "DATA")
        os.makedirs(data_root)
        files = write_catalog(catalog, app_id, host_id, published, data_root)
        log_path = os.path.join(tmp, "hearthd.log")
        procs = []
        log = open(log_path, "w")
        try:
            drive(args, docker, env, port, published, catalog, data, files, log, log_path, procs, api, app_id, host_id)
        finally:
            for proc in procs:
                if proc.poll() is None:
                    proc.terminate()
                    try:
                        proc.wait(timeout=10)
                    except subprocess.TimeoutExpired:
                        proc.kill()
            log.close()
            for project in (app_id, host_id):
                installed = os.path.join(data, "stacks", project, "compose.yaml")
                compose_down(docker, env, project, installed if os.path.isfile(installed) else files[project])
            if base.failed:
                print("--- hearthd output ---")
                print(open(log_path).read()[-4000:])
    adopt_running(args, docker, env)
    sys.exit(1 if base.failed else 0)


def adopt_running(args, docker, env):
    """A stack CasaOS-style already `compose up`'d is adopted by
    `--import-casaos --apply` without recreating its container."""
    project = f"hearthadopt-{os.getpid()}"
    with tempfile.TemporaryDirectory() as tmp:
        folder = os.path.join(tmp, "casaos", "apps", project)
        os.makedirs(folder)
        file = os.path.join(folder, "docker-compose.yml")
        with open(file, "w") as handle:
            handle.write(f"name: {project}\nservices:\n  web:\n    image: {IMAGE}\n"
                         "    command: [\"sh\", \"-c\", \"sleep 3600\"]\n")
        try:
            up = subprocess.run([docker, "compose", "--project-name", project, "--file", file, "up", "--detach"],
                                cwd=folder, capture_output=True, text=True, env=env, timeout=180)
            base.check("a CasaOS-style stack is running", up.returncode == 0, last_line(up.stderr))
            if up.returncode != 0:
                return
            ids = lambda: run_docker(docker, env, ["ps", "--quiet", "--no-trunc", "--filter",
                                                   f"label=com.docker.compose.project={project}"]).stdout.split()
            before = ids()
            command = [args.hearthd, "--import-casaos", os.path.join(tmp, "casaos"),
                       "--casaos-conf", os.path.join(tmp, "none.conf"), "--data", os.path.join(tmp, "data"),
                       "--data-root", tmp, "--web", os.path.join(ROOT, "web"),
                       "--docker", docker, "--docker-host", args.docker_host]
            dry = subprocess.run(command, capture_output=True, text=True, timeout=60)
            base.check("the dry run lists the app and changes nothing",
                       dry.returncode == 0 and f"adopt  {project}" in dry.stdout
                       and not os.path.exists(os.path.join(tmp, "data", "stacks", project)), dry.stdout + dry.stderr)
            applied = subprocess.run(command + ["--apply"], capture_output=True, text=True, timeout=180)
            base.check("--apply adopts it", applied.returncode == 0 and f"ok     {project}" in applied.stdout,
                       applied.stdout[-400:] + applied.stderr[-400:])
            after = ids()
            base.check("the running container was adopted, not recreated", before and before == after, (before, after))
            # An app stopped in CasaOS: adopting it again must not start it.
            run_docker(docker, env, ["stop", "--time", "1", *before])
            again = subprocess.run(command + ["--apply"], capture_output=True, text=True, timeout=180)
            everything = run_docker(docker, env, ["ps", "--all", "--quiet", "--no-trunc", "--filter",
                                                  f"label=com.docker.compose.project={project}"]).stdout.split()
            base.check("a stopped app is adopted and stays stopped",
                       again.returncode == 0 and f"ok     {project}" in again.stdout
                       and ids() == [] and everything == before,
                       (again.stdout[-400:] + again.stderr[-400:], ids(), everything))
        finally:
            compose_down(docker, env, project, file)


def drive(args, docker, env, port, published, catalog, data, files, log, log_path, procs, api, app_id, host_id):
    for folder, needle in ((app_id, str(published)), (host_id, "network_mode: host")):
        rendered = subprocess.run(
            [docker, "compose", "--file", files[folder], "config"],
            cwd=os.path.dirname(files[folder]),
            capture_output=True,
            text=True,
            env=env,
            timeout=60,
        )
        ok = rendered.returncode == 0 and IMAGE in rendered.stdout and needle in rendered.stdout
        base.check(
            f"compose config accepts {folder}",
            ok,
            "" if ok else (last_line(rendered.stderr) or last_line(rendered.stdout) or "compose config failed"),
        )
        if not ok:
            return

    command = [
        args.hearthd, "--bind", f"127.0.0.1:{port}",
        "--web", os.path.join(ROOT, "web"),
        "--catalog", catalog, "--data", data, "--docker", docker,
        "--data-root", os.path.join(os.path.dirname(data), "DATA"),
    ]
    server = subprocess.Popen(command, stderr=log, env=env)
    procs.append(server)
    deadline = time.time() + 15
    while time.time() < deadline and server.poll() is None and not server_up(port):
        time.sleep(0.1)
    if server.poll() is not None or not server_up(port):
        base.check("hearthd starts", False, f"exit {server.poll()}")
        return
    logged = open(log_path).read()
    base.check("hearthd logged the API version", f"Docker API {api} (" in logged, logged[-400:])

    status, _, set_cookie = base.request(port, "POST", "/api/setup", {"password": base.PASSWORD})
    cookie = (set_cookie or "").split(";")[0]
    base.check("first run sets the password", status == 200 and cookie.startswith("hearth_session="), status)
    if status != 200:
        return
    ws = base.Socket(port, cookie)
    base.check("the socket opens", ws.status == 101, ws.status)
    if ws.status != 101:
        return
    hello = ws.of("hello")
    base.check("hello is a real engine, not demo mode", hello and hello["demo"] is False and hello["version"] == 12, hello)

    ws.send({"type": "store"})
    store = ws.of("store")
    catalog_ids = {app["id"] for app in store["apps"]} if store else set()
    base.check("the tiny catalog is listed", catalog_ids == {app_id, host_id}, sorted(catalog_ids))

    install(ws, app_id, "Probe")
    apps = ws.apps(lambda found: found.get(app_id, {}).get("state") == "running", 40)
    app = apps[app_id] if apps else None
    base.check(
        "the installed app is running and managed",
        app and app["managed"] and app["name"] == "Probe" and app["port"] == published,
        app,
    )
    if not app or not app["containers"]:
        return

    ws.send({"type": "watch", "id": app_id})
    detail = ws.of("app_detail")
    containers = (detail or {}).get("containers") or []
    container = containers[0] if containers else None
    raw, err = None, "no inspect"
    if container:
        inspected = run_docker(docker, env, ["inspect", container["id"]])
        if inspected.returncode == 0:
            raw = json.loads(inspected.stdout)[0]
        else:
            err = last_line(inspected.stderr)
    if raw is None or container is None:
        base.check("inspect matches the engine", False, err)
    else:
        ok, why = cross_check(container, raw)
        base.check("inspect matches the engine", ok, why)
        bind = os.path.realpath(os.path.join(data, "stacks", app_id, "data"))
        mounts = container["mounts"]
        base.check(
            "the bind is the stack folder",
            any(item["target"] == "/data" and os.path.realpath(item["source"]) == bind for item in mounts),
            mounts,
        )
        env_map = dict(container["env"])
        base.check(
            "environment secrets are masked",
            env_map.get("TZ") == "Africa/Cairo" and env_map.get("PROBE_TOKEN") == "••••••••" and env_map.get("EMPTY_TOKEN") == "",
            env_map,
        )
        base.check(
            "one TCP port is published",
            container["ports"] == [{"host": published, "container": 8080, "proto": "tcp"}],
            container["ports"],
        )

    stated = ws.apps(lambda found: found.get(app_id, {}).get("mem", 0) > 0, 25)
    stats = run_docker(docker, env, ["stats", "--no-stream", "--no-trunc", "--format", "{{json .}}"])
    rows = []
    for line in stats.stdout.splitlines():
        line = line.strip()
        if line:
            try:
                rows.append(json.loads(line))
            except ValueError:
                pass
    own = next((row for row in rows if container and row.get("ID") == container["id"]), None)
    engine_mem = mem_bytes(own.get("MemUsage")) if own else None
    hearth_mem = None if not stated else stated[app_id]["mem"]
    base.check(
        "stats memory matches the engine",
        stats.returncode == 0 and engine_mem is not None and hearth_mem is not None and abs(hearth_mem - engine_mem) <= MEM_SLACK,
        f"hearthd={hearth_mem} engine={None if own is None else own.get('MemUsage')} parsed={engine_mem}",
    )

    first = ws.of("log", 15)
    followed = ws.of("log", 8)
    lines = (first or {}).get("lines") or []
    more = (followed or {}).get("lines") or []
    base.check(
        "logs follow the container, timestamps included",
        stamped(lines, "hearth-probe-ready") and stamped(more, "hearth-probe-tick"),
        (lines[:1], more[:1]),
    )
    ws.send({"type": "watch", "id": None})

    install(ws, host_id, "Probe host")
    host_apps = ws.apps(lambda found: found.get(host_id, {}).get("state") == "running", 40)
    host = host_apps[host_id] if host_apps else None
    base.check("the host-network app is running", host and host["managed"] and host["port"] is None, host)
    host_data = os.path.join(os.path.dirname(data), "DATA", "AppData", host_id)
    base.check("its bind folder under the data root was created", os.path.isdir(os.path.join(host_data, "config")), host_data)
    if host and host["containers"]:
        ws.send({"type": "watch", "id": host_id})
        host_detail = ws.of("app_detail", 15)
        host_containers = (host_detail or {}).get("containers") or []
        host_container = host_containers[0] if host_containers else None
        host_raw = None
        if host_container:
            inspected = run_docker(docker, env, ["inspect", host_container["id"]])
            if inspected.returncode == 0:
                host_raw = json.loads(inspected.stdout)[0]
        if host_raw is None or host_container is None:
            base.check("host network publishes nothing", False, "inspect failed")
        else:
            ok, why = cross_check(host_container, host_raw)
            base.check("host-network inspect matches the engine", ok, why)
            base.check(
                "host network publishes nothing",
                host_container["networks"] == ["host"] and host_container["ports"] == [],
                (host_container["networks"], host_container["ports"]),
            )
        # A line from the previous app can already be buffered. Wait for this one.
        host_log = ws.wait(
            lambda message: message["type"] == "log"
            and message.get("id") == host_id
            and stamped(message.get("lines") or [], "hearth-host-ready"),
            15,
        )
        base.check(
            "a host-network log line arrives, timestamp included",
            host_log is not None,
            None if host_log is None else host_log.get("lines", [])[:2],
        )
        ws.send({"type": "watch", "id": None})

    ws.send({"type": "set_app", "id": app_id, "running": False})
    stopped = ws.apps(lambda found: found.get(app_id, {}).get("state") == "stopped", 40)
    base.check("stopping the app", stopped is not None)
    ws.send({"type": "set_app", "id": app_id, "running": True})
    started = ws.apps(lambda found: found.get(app_id, {}).get("state") == "running", 40)
    base.check("starting the app", started is not None)

    check_updates(ws, docker, env, container["image"] if container else IMAGE, app_id)

    # A file the container writes as root, which the user running this
    # (hearth on a server) can neither read nor delete. Backup, restore and
    # remove-with-data do that part in a busybox container instead.
    root_file = os.path.join(data, "stacks", app_id, "data", "root-owned")
    if container:
        run_docker(docker, env, ["exec", container["id"], "sh", "-c", "echo hearth > /data/root-owned && chmod 600 /data/root-owned"])
    owned = os.stat(root_file) if os.path.lexists(root_file) else None
    base.check("the container wrote a file only root may read", owned is not None and owned.st_uid == 0 and owned.st_mode & 0o777 == 0o600,
               owned and (owned.st_uid, oct(owned.st_mode & 0o777)))
    if os.getuid() == 0:
        print("skip  root-owned files  [this runs as root, so the plain path is taken and the container is not]")

    ws.send({"type": "backup", "id": app_id})
    state, lines = ws.job("Backing up Probe", 90)
    backups = os.path.join(data, "backups")
    names = os.listdir(backups) if os.path.isdir(backups) else []
    base.check(
        "a backup archive is written",
        state == "done" and len(names) == 1 and names[0].startswith(f"{app_id}-") and names[0].endswith(".tar.gz"),
        (state, lines[-3:], names),
    )
    listing = ""
    if names:
        listing = subprocess.run(
            ["tar", "-tzf", os.path.join(backups, names[0])],
            capture_output=True, text=True,
        ).stdout
    base.check("the archive holds the compose file", f"{app_id}/compose.yaml" in listing, listing.strip())
    owners = ""
    if names:
        archive = os.path.join(backups, names[0])
        owners = subprocess.run(["tar", "-tvzf", archive, "--numeric-owner"], capture_output=True, text=True).stdout
        base.check("the archive belongs to hearthd's user", os.stat(archive).st_uid == os.getuid(), os.stat(archive).st_uid)
    base.check("the archive holds the root-owned file, as root's",
               any(line.split()[1:2] == ["0/0"] and line.endswith(f"{app_id}/data/root-owned") for line in owners.splitlines()),
               owners.strip())
    again = ws.apps(lambda found: found.get(app_id, {}).get("state") == "running", 40)
    base.check("the app is started again after backup", again is not None)

    # Restore the archive over a changed compose file: the same container
    # name comes back running, from the archived file.
    compose_file = os.path.join(data, "stacks", app_id, "compose.yaml")
    archived = open(compose_file).read()
    with open(compose_file, "a") as f:
        f.write("# changed after the backup\n")
    names_before = sorted(c["name"] for c in (again or {}).get(app_id, {}).get("containers", []))
    ws.send({"type": "restore", "id": app_id, "file": names[0] if names else ""})
    state, lines = ws.job("Restoring Probe", 120)
    back = ws.apps(lambda found: found.get(app_id, {}).get("state") == "running", 40)
    names_after = sorted(c["name"] for c in (back or {}).get(app_id, {}).get("containers", []))
    base.check(
        "restoring brings the archived folder back, and the same container runs",
        state == "done" and back is not None and open(compose_file).read() == archived
        and names_after == names_before and names_after,
        (state, lines[-3:], names_before, names_after),
    )
    owned = os.stat(root_file) if os.path.lexists(root_file) else None
    base.check(
        "the root-owned file comes back with its owner and mode, and the old folder is gone",
        owned is not None and owned.st_uid == 0 and owned.st_mode & 0o777 == 0o600
        and not [n for n in os.listdir(os.path.join(data, "stacks")) if n.startswith(f"{app_id}.") or n.startswith(".restore-")],
        (owned and (owned.st_uid, oct(owned.st_mode & 0o777)), os.listdir(os.path.join(data, "stacks"))),
    )
    # The folder is kept by the removal below; the temp folder must still go.
    for item in (back or {}).get(app_id, {}).get("containers", [])[:1]:
        run_docker(docker, env, ["exec", item["id"], "rm", "-f", "/data/root-owned"])

    remove(ws, app_id, False)
    kept = os.path.join(data, "stacks", app_id)
    gone = ws.apps(lambda found: app_id not in found, 30)
    base.check(
        "removing keeps the data folder",
        gone is not None and os.path.isdir(kept) and not os.path.exists(os.path.join(kept, "compose.yaml")),
        kept,
    )
    # Remove-with-data meets a folder only root may read or delete.
    for item in (host or {}).get("containers", [])[:1]:
        run_docker(docker, env, ["exec", item["id"], "sh", "-c", "mkdir /config/private && echo x > /config/private/f && chmod 700 /config/private"])
    private = os.path.join(os.path.dirname(data), "DATA", "AppData", host_id, "config", "private")
    base.check("the host-network app made a folder only root may enter",
               os.path.isdir(private) and os.stat(private).st_uid == 0)
    remove(ws, host_id, True)
    host_gone = ws.apps(lambda found: host_id not in found, 30)
    base.check(
        "removing the host-network app deletes its folder and its data-root folder",
        host_gone is not None and not os.path.exists(os.path.join(data, "stacks", host_id))
        and not os.path.exists(os.path.join(os.path.dirname(data), "DATA", "AppData", host_id))
        and os.path.isdir(os.path.join(os.path.dirname(data), "DATA")),
    )
    ws.sock.close()


def install(ws, app_id, title):
    ws.send({"type": "get_compose", "id": app_id, "store": True})
    compose = ws.of("compose")
    base.check(f"{title} compose is readable", compose and compose["id"] == app_id and "services:" in compose["text"], compose and compose.get("path"))
    if not compose:
        return
    ws.send({"type": "install", "id": app_id, "compose": compose["text"]})
    state, lines = ws.job(f"Installing {title}", 180)
    base.check(
        f"installing {title} runs compose up",
        state == "done" and any("up --detach --wait" in line for line in lines),
        (state, lines[-4:]),
    )


def remove(ws, app_id, delete_data):
    ws.send({"type": "remove", "id": app_id, "delete_data": delete_data})
    state, lines = ws.job("Removing", 90)
    base.check(f"removing {app_id} finishes", state == "done", (state, lines[-3:]))


def check_updates(ws, docker, env, image, app_id):
    reached, err = registry_reachable(docker, env, image)
    ws.pending = [message for message in ws.pending if message["type"] not in ("error", "event", "snapshot")]
    ws.send({"type": "check_updates"})
    notice = ws.wait(lambda message: message["type"] == "notice" and "registries" in message.get("text", ""), 10)
    base.check("update check starts", notice is not None, notice)
    if not reached:
        if err:
            print(f"skip  update check  [registry unreachable: {err}]")
        return
    # The image was just pulled at this tag. A newer digest would fail here;
    # phase 0 does not build an outdated image to exercise that path.
    found = ws.wait(
        lambda message: (
            message["type"] == "error"
            or message["type"] == "event" and "Newer images" in message.get("text", "")
            or message["type"] == "snapshot" and any(app["id"] == app_id and app["update"] for app in message["apps"])
        ),
        8,
    )
    detail = f"{image} is pinned; phase 0 only checks that a current image stays unmarked"
    base.check("update check leaves a current image unmarked", found is None, detail if found is None else found)


def registry_reachable(docker, env, image):
    """Whether the registry answers. The digest itself is hearthd's to read."""
    try:
        result = run_docker(
            docker, env,
            ["buildx", "imagetools", "inspect", image, "--format", "{{json .Manifest}}"],
            timeout=40,
        )
    except subprocess.TimeoutExpired:
        return False, "timed out"
    if result.returncode == 0:
        return True, None
    err = last_line(result.stderr) or last_line(result.stdout) or "registry unreachable"
    if "not a docker command" in err or "unknown command" in err:
        base.check("update check can ask the registry", False, err)
        return False, None
    if unreachable(err):
        return False, err
    base.check("update check reaches the registry", False, err)
    return False, None


if __name__ == "__main__":
    main()
