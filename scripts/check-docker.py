#!/usr/bin/env python3
"""Drive hearthd against a real container engine.

Usage, from the project root, after `cargo build -p hearthd`:

    python3 scripts/check-docker.py --docker-host unix:///var/run/docker.sock
    python3 scripts/check-docker.py --require --docker-host unix:///run/kiri/docker.sock

Installs a small catalog app through the same WebSocket messages as
check-server.py, on the engine selected by `--docker-host`. Checks container
inspect, stats, `logs --follow`, and a second app with `network_mode: host`,
then reads a log line, stops, starts, checks for updates, backs up and
removes. The compose file publishes one TCP port and bind-mounts a folder
under the temp stacks directory. No GPU, no macvlan, no other mount type.

Skips (exit 0) when the engine is not installed or not answering, so everyday
CI without Docker still passes. `--require` makes that skip a failure, which
is how the real-engine gate is run. A registry that cannot be reached skips
only the update-check assertion; a failed `compose up` still fails the run.

Needs python3 and a `docker` CLI that can talk to the engine. The user running
it must be allowed to use that engine's socket.
"""

import argparse
import importlib.util
import json
import os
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
# The same hints hearthd uses before an environment value leaves the server.
SECRET_HINTS = ("PASS", "SECRET", "TOKEN", "KEY", "CREDENTIAL", "AUTH")
MASK = "••••••••"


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
    text = err.lower()
    return any(part in text for part in (
        "no such file or directory",
        "is the docker daemon running",
        "cannot connect to the docker daemon",
        "connection refused",
        "no such file",
        "timed out",
    ))


def unreachable(err):
    text = err.lower()
    return any(part in text for part in (
        "timeout",
        "timed out",
        "connection refused",
        "connection reset",
        "no such host",
        "network is unreachable",
        "temporary failure in name resolution",
        "i/o timeout",
        "dial tcp",
        "tls handshake",
        "no route to host",
        "context deadline exceeded",
        "failed to resolve",
    ))


def bridge_compose(port):
    return f"""name: probe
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


HOST_COMPOSE = f"""name: probehost
services:
  web:
    image: {IMAGE}
    command: ["sh", "-c", "echo hearth-host-ready; sleep 3600"]
    network_mode: host
    restart: unless-stopped

x-casaos:
  title:
    en_us: Probe host
  tagline:
    en_us: A container on the host network.
  category: Tools
"""


def write_catalog(root, port):
    files = {}
    for folder, text in (("Probe", bridge_compose(port)), ("ProbeHost", HOST_COMPOSE)):
        dest = os.path.join(root, "Apps", folder)
        os.makedirs(dest)
        path = os.path.join(dest, "docker-compose.yml")
        with open(path, "w") as handle:
            handle.write(text)
        files[folder] = path
    return files


def free_tcp_port():
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("0.0.0.0", 0))
        return sock.getsockname()[1]


def server_up(port):
    try:
        socket.create_connection(("127.0.0.1", port), 0.3).close()
        return True
    except OSError:
        return False


def latest_apps(ws):
    snaps = [message for message in ws.pending if message["type"] == "snapshot"]
    if not snaps:
        return None
    return {app["id"]: app for app in snaps[-1]["apps"]}


def wait_apps(ws, want, timeout=20):
    current = latest_apps(ws)
    if current and want(current):
        return current
    return ws.apps(want, timeout)


def mask_env(pairs):
    masked = {}
    for item in pairs or []:
        if "=" not in item:
            continue
        key, value = item.split("=", 1)
        if value and any(hint in key.upper() for hint in SECRET_HINTS):
            value = MASK
        masked[key] = value
    return masked


def ports_of(raw):
    found = []
    for key, bindings in (raw.get("NetworkSettings", {}).get("Ports") or {}).items():
        container, _, proto = key.partition("/")
        proto = proto or "tcp"
        for binding in bindings or []:
            host = str((binding or {}).get("HostPort") or "")
            if host.isdigit() and container.isdigit():
                found.append({"host": int(host), "container": int(container), "proto": proto})
    found.sort(key=lambda port: (port["host"], port["proto"], port["container"]))
    deduped = []
    for port in found:
        if port not in deduped:
            deduped.append(port)
    return deduped


def mounts_of(raw):
    mounts = []
    for mount in raw.get("Mounts") or []:
        name = mount.get("Name") or ""
        source = name if name else (mount.get("Source") or "")
        mounts.append({"source": source, "target": mount.get("Destination") or ""})
    return mounts


def same_rows(left, right):
    def key(row):
        return tuple(sorted(row.items()))
    return sorted(left, key=key) == sorted(right, key=key)


def cross_check(detail, raw):
    """hearthd's container view against the fields `parse_inspect` reads."""
    containers = detail.get("containers") or []
    if len(containers) != 1:
        return False, f"{len(containers)} containers"
    got = containers[0]
    name = (raw.get("Name") or "").lstrip("/")
    state = raw.get("State") or {}
    config = raw.get("Config") or {}
    policy = ((raw.get("HostConfig") or {}).get("RestartPolicy") or {}).get("Name") or ""
    networks = sorted((raw.get("NetworkSettings") or {}).get("Networks") or [])
    problems = []
    if got["id"] != raw.get("Id"):
        problems.append("id")
    if got["name"] != name:
        problems.append(f"name {got['name']!r} != {name!r}")
    if got["image"] != (config.get("Image") or ""):
        problems.append(f"image {got['image']!r}")
    if got["state"] != (state.get("Status") or ""):
        problems.append(f"state {got['state']!r}")
    if got["started_at"] != (state.get("StartedAt") or ""):
        problems.append("started_at")
    if got["restart_policy"] != policy:
        problems.append(f"restart {got['restart_policy']!r} != {policy!r}")
    if got["restart_count"] != (raw.get("RestartCount") or 0):
        problems.append("restart_count")
    if got["exit_code"] != (state.get("ExitCode") or 0):
        problems.append("exit_code")
    if not same_rows(got["ports"], ports_of(raw)):
        problems.append(f"ports {got['ports']} != {ports_of(raw)}")
    if not same_rows(got["mounts"], mounts_of(raw)):
        problems.append(f"mounts {got['mounts']} != {mounts_of(raw)}")
    if dict(got["env"]) != mask_env(config.get("Env")):
        problems.append("env")
    if got["networks"] != networks:
        problems.append(f"networks {got['networks']} != {networks}")
    return not problems, "; ".join(problems)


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
    parser.add_argument("--require", action="store_true", help="exit non-zero when the engine is not answering")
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
            docker,
            env,
            ["version", "--format", "{{.Server.APIVersion}} {{.Server.Version}}"],
            timeout=15,
        )
    except subprocess.TimeoutExpired:
        give_up(args, "docker version timed out")
    if probed.returncode != 0 or not probed.stdout.strip():
        err = last_line(probed.stderr) or last_line(probed.stdout) or "docker version failed"
        if "permission denied" in err.lower():
            base.check("engine answers", False, err)
            sys.exit(1)
        if absent_engine(err) or probed.returncode != 0:
            give_up(args, err)
        give_up(args, err)
    api, _, server = probed.stdout.strip().partition(" ")
    if not api:
        give_up(args, "the engine returned an empty API version")
    base.check("engine answers", True, f"{args.docker_host} server {server or '?'} api {api}")

    port = base.free_port()
    published = free_tcp_port()
    with tempfile.TemporaryDirectory() as tmp:
        catalog = os.path.join(tmp, "catalog")
        data = os.path.join(tmp, "data")
        files = write_catalog(catalog, published)
        log_path = os.path.join(tmp, "hearthd.log")
        procs = []
        log = open(log_path, "w")
        try:
            drive(args, docker, env, port, published, catalog, data, files, log, procs)
        finally:
            for proc in procs:
                if proc.poll() is None:
                    proc.terminate()
                    try:
                        proc.wait(timeout=10)
                    except subprocess.TimeoutExpired:
                        proc.kill()
            log.close()
            for project, folder in (("probe", "Probe"), ("probehost", "ProbeHost")):
                installed = os.path.join(data, "stacks", project, "compose.yaml")
                compose_down(docker, env, project, installed if os.path.isfile(installed) else files[folder])
            if base.failed:
                print("--- hearthd output ---")
                print(open(log_path).read()[-4000:])
    sys.exit(1 if base.failed else 0)


def drive(args, docker, env, port, published, catalog, data, files, log, procs):
    for folder, needle in (("Probe", str(published)), ("ProbeHost", "network_mode: host")):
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
        args.hearthd,
        "--bind",
        f"127.0.0.1:{port}",
        "--web",
        os.path.join(ROOT, "web"),
        "--catalog",
        catalog,
        "--data",
        data,
        "--docker",
        docker,
    ]
    server = subprocess.Popen(command, stderr=log, env=env)
    procs.append(server)
    deadline = time.time() + 15
    while time.time() < deadline and server.poll() is None and not server_up(port):
        time.sleep(0.1)
    if server.poll() is not None or not server_up(port):
        base.check("hearthd starts", False, f"exit {server.poll()}")
        return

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
    base.check("hello is a real engine, not demo mode", hello and hello["demo"] is False and hello["version"] == 2, hello)

    ws.send({"type": "store"})
    store = ws.of("store")
    catalog_ids = {app["id"] for app in store["apps"]} if store else set()
    base.check("the tiny catalog is listed", catalog_ids == {"probe", "probehost"}, sorted(catalog_ids))

    install(ws, "probe", "Probe")
    apps = wait_apps(ws, lambda found: found.get("probe", {}).get("state") == "running", 40)
    app = apps["probe"] if apps else None
    base.check(
        "the installed app is running and managed",
        app and app["managed"] and app["name"] == "Probe" and app["port"] == published,
        app,
    )
    if not app or not app["containers"]:
        return

    ws.send({"type": "watch", "id": "probe"})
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
    if raw is None:
        base.check("inspect matches the engine", False, err)
    else:
        ok, why = cross_check(detail, raw)
        base.check("inspect matches the engine", ok, why)
        bind = os.path.realpath(os.path.join(data, "stacks", "probe", "data"))
        mounts = container["mounts"]
        base.check(
            "the bind is the stack folder",
            any(item["target"] == "/data" and os.path.realpath(item["source"]) == bind for item in mounts),
            mounts,
        )
        env_map = dict(container["env"])
        base.check(
            "environment secrets are masked",
            env_map.get("TZ") == "Africa/Cairo" and env_map.get("PROBE_TOKEN") == MASK and env_map.get("EMPTY_TOKEN") == "",
            env_map,
        )
        base.check(
            "one TCP port is published",
            container["ports"] == [{"host": published, "container": 8080, "proto": "tcp"}],
            container["ports"],
        )

    stated = wait_apps(ws, lambda found: found.get("probe", {}).get("mem", 0) > 0, 25)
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
    base.check(
        "stats report memory for the container",
        stats.returncode == 0 and stated is not None and own is not None and stated["probe"]["mem"] > 0,
        f"hearthd mem={None if not stated else stated['probe']['mem']} engine={None if own is None else own.get('MemUsage')}",
    )

    first = ws.of("log", 15)
    followed = ws.of("log", 8)
    lines = (first or {}).get("lines") or []
    more = (followed or {}).get("lines") or []
    base.check(
        "logs follow the container",
        any("hearth-probe-ready" in line or "hearth-probe-tick" in line for line in lines) and len(more) >= 1,
        (lines[:1], more[:1]),
    )
    ws.send({"type": "watch", "id": None})

    install(ws, "probehost", "Probe host")
    host_apps = wait_apps(ws, lambda found: found.get("probehost", {}).get("state") == "running", 40)
    host = host_apps["probehost"] if host_apps else None
    base.check("the host-network app is running", host and host["managed"] and host["port"] is None, host)
    if host and host["containers"]:
        ws.send({"type": "watch", "id": "probehost"})
        host_detail = ws.of("app_detail", 15)
        host_containers = (host_detail or {}).get("containers") or []
        host_container = host_containers[0] if host_containers else None
        host_raw = None
        if host_container:
            inspected = run_docker(docker, env, ["inspect", host_container["id"]])
            if inspected.returncode == 0:
                host_raw = json.loads(inspected.stdout)[0]
        if host_raw is None:
            base.check("host network publishes nothing", False, "inspect failed")
        else:
            ok, why = cross_check(host_detail, host_raw)
            base.check("host-network inspect matches the engine", ok, why)
            base.check(
                "host network publishes nothing",
                host_container["networks"] == ["host"] and host_container["ports"] == [],
                (host_container["networks"], host_container["ports"]),
            )
        # A line from the app we were following can already be in the buffer.
        # Wait for this app's own line instead of trusting whichever arrives first.
        host_log = ws.wait(
            lambda message: message["type"] == "log"
            and message.get("id") == "probehost"
            and any("hearth-host-ready" in line for line in message.get("lines") or []),
            15,
        )
        base.check(
            "a host-network log line arrives",
            host_log is not None,
            None if host_log is None else host_log.get("lines", [])[:2],
        )
        ws.send({"type": "watch", "id": None})

    ws.send({"type": "set_app", "id": "probe", "running": False})
    stopped = wait_apps(ws, lambda found: found.get("probe", {}).get("state") == "stopped", 40)
    base.check("stopping the app", stopped is not None)
    ws.send({"type": "set_app", "id": "probe", "running": True})
    started = wait_apps(ws, lambda found: found.get("probe", {}).get("state") == "running", 40)
    base.check("starting the app", started is not None)

    check_updates(ws, docker, env, container["image"] if container else IMAGE)

    ws.send({"type": "backup", "id": "probe"})
    state, lines = ws.job("Backing up Probe", 90)
    backups = os.path.join(data, "backups")
    names = os.listdir(backups) if os.path.isdir(backups) else []
    base.check(
        "a backup archive is written",
        state == "done" and len(names) == 1 and names[0].startswith("probe-") and names[0].endswith(".tar.gz"),
        (state, lines[-3:], names),
    )
    listing = ""
    if names:
        listing = subprocess.run(
            ["tar", "-tzf", os.path.join(backups, names[0])],
            capture_output=True,
            text=True,
        ).stdout
    base.check("the archive holds the compose file", "probe/compose.yaml" in listing, listing.strip())
    again = wait_apps(ws, lambda found: found.get("probe", {}).get("state") == "running", 40)
    base.check("the app is started again after backup", again is not None)

    remove(ws, "probe", False)
    kept = os.path.join(data, "stacks", "probe")
    gone = wait_apps(ws, lambda found: "probe" not in found, 30)
    base.check(
        "removing keeps the data folder",
        gone is not None and os.path.isdir(kept) and not os.path.exists(os.path.join(kept, "compose.yaml")),
        kept,
    )
    remove(ws, "probehost", True)
    host_gone = wait_apps(ws, lambda found: "probehost" not in found, 30)
    base.check(
        "removing the host-network app deletes its folder",
        host_gone is not None and not os.path.exists(os.path.join(data, "stacks", "probehost")),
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
        state == "done" and any("up --detach" in line for line in lines),
        (state, lines[-4:]),
    )


def remove(ws, app_id, delete_data):
    ws.send({"type": "remove", "id": app_id, "delete_data": delete_data})
    state, lines = ws.job("Removing", 90)
    base.check(f"removing {app_id} finishes", state == "done", (state, lines[-3:]))


def check_updates(ws, docker, env, image):
    remote, err = registry_digest(docker, env, image)
    local = local_digests(docker, env, image) if remote else []
    ws.pending = [message for message in ws.pending if message["type"] not in ("error", "event", "snapshot")]
    ws.send({"type": "check_updates"})
    notice = ws.wait(lambda message: message["type"] == "notice" and "registries" in message.get("text", ""), 10)
    base.check("update check starts", notice is not None, notice)
    if remote is None:
        if err:
            print(f"skip  update check  [registry unreachable: {err}]")
        return
    expect = bool(local) and remote not in local
    detail = f"image={image} local={local[:1]} remote={remote} update={expect}"
    if expect:
        found = ws.wait(
            lambda message: (
                message["type"] == "event" and "Newer images" in message.get("text", "")
                or message["type"] == "snapshot" and any(app["id"] == "probe" and app["update"] for app in message["apps"])
            ),
            20,
        )
        base.check("update check flags the newer digest", found is not None, detail)
        return
    found = ws.wait(
        lambda message: (
            message["type"] == "error"
            or message["type"] == "event" and "Newer images" in message.get("text", "")
            or message["type"] == "snapshot" and any(app["id"] == "probe" and app["update"] for app in message["apps"])
        ),
        8,
    )
    base.check("update check leaves a current image unmarked", found is None, detail if found is None else found)


def registry_digest(docker, env, image):
    try:
        result = run_docker(
            docker,
            env,
            ["buildx", "imagetools", "inspect", image, "--format", "{{json .Manifest}}"],
            timeout=40,
        )
    except subprocess.TimeoutExpired:
        return None, "timed out"
    if result.returncode != 0:
        err = last_line(result.stderr) or last_line(result.stdout) or "registry unreachable"
        if "not a docker command" in err or "unknown command" in err:
            base.check("update check can ask the registry", False, err)
            return None, None
        if unreachable(err):
            return None, err
        base.check("update check reaches the registry", False, err)
        return None, None
    try:
        return json.loads(result.stdout)["digest"], None
    except (ValueError, KeyError, TypeError) as exc:
        base.check("update check reaches the registry", False, f"unexpected answer: {exc}")
        return None, None


def local_digests(docker, env, image):
    result = run_docker(docker, env, ["image", "inspect", "--format", "{{json .RepoDigests}}", image])
    if result.returncode != 0:
        return []
    try:
        entries = json.loads(result.stdout)
    except ValueError:
        return []
    return [entry.split("@", 1)[1] for entry in entries if isinstance(entry, str) and "@" in entry]


if __name__ == "__main__":
    main()
