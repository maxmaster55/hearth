#!/usr/bin/env python3
"""End-to-end check of hearthd, without a browser.

Usage, from the project root, after `cargo build -p hearthd -p fake-docker`:

    python3 scripts/check-server.py [--hearthd PATH]

Starts `hearthd --demo` on a throwaway data folder, sets a password, opens the
WebSocket and drives every command against the simulated Docker. Prints one
line per check and exits non-zero if any fails. Needs only python3.
"""

import argparse
import base64
import contextlib
import http.client
import io
import json
import os
import platform
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
import zipfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PASSWORD = "correct horse battery"
failed = 0


def check(name, ok, detail=""):
    global failed
    failed += not ok
    print(("ok    " if ok else "FAIL  ") + name + (f"  [{detail}]" if detail else ""))


class Socket:
    """Just enough WebSocket to talk JSON text frames to hearthd."""

    def __init__(self, port, cookie, path="/ws", origin=None):
        self.sock = socket.create_connection(("127.0.0.1", port))
        key = base64.b64encode(os.urandom(16)).decode()
        lines = [f"GET {path} HTTP/1.1", f"Host: 127.0.0.1:{port}", "Upgrade: websocket",
                 "Connection: Upgrade", f"Sec-WebSocket-Key: {key}", "Sec-WebSocket-Version: 13"]
        if cookie:
            lines.append(f"Cookie: {cookie}")
        if origin:
            lines.append(f"Origin: {origin}")
        self.sock.sendall(("\r\n".join(lines) + "\r\n\r\n").encode())
        head = b""
        while b"\r\n\r\n" not in head:
            chunk = self.sock.recv(1)
            if not chunk:
                break
            head += chunk
        self.status = int(head.split(b" ")[1]) if head else 0
        self.buffer = b""
        self.pending = []

    def _read(self, count):
        while len(self.buffer) < count:
            chunk = self.sock.recv(65536)
            if not chunk:
                raise ConnectionError("socket closed")
            self.buffer += chunk
        out, self.buffer = self.buffer[:count], self.buffer[count:]
        return out

    def _frame(self):
        first, second = self._read(2)
        length = second & 0x7F
        if length == 126:
            length = struct.unpack(">H", self._read(2))[0]
        elif length == 127:
            length = struct.unpack(">Q", self._read(8))[0]
        return first & 0x0F, self._read(length)

    def send(self, message):
        self._send_frame(0x1, json.dumps(message).encode())

    def send_bytes(self, data):
        self._send_frame(0x2, data)

    def _send_frame(self, opcode, payload):
        mask = os.urandom(4)
        head = bytes([0x80 | opcode])
        if len(payload) < 126:
            head += bytes([0x80 | len(payload)])
        elif len(payload) < 65536:
            head += bytes([0x80 | 126]) + struct.pack(">H", len(payload))
        else:
            head += bytes([0x80 | 127]) + struct.pack(">Q", len(payload))
        self.sock.sendall(head + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(payload)))

    def raw(self, timeout=5.0):
        """The next frame as (opcode, bytes), or None on timeout."""
        self.sock.settimeout(timeout)
        try:
            return self._frame()
        except (socket.timeout, TimeoutError):
            return None

    def wait(self, want, timeout=10.0):
        """The first message for which `want(message)` is true."""
        for i, message in enumerate(self.pending):
            if want(message):
                return self.pending.pop(i)
        deadline = time.time() + timeout
        while time.time() < deadline:
            frame = self.raw(max(0.05, deadline - time.time()))
            if frame is None:
                break
            if frame[0] == 0x1:
                message = json.loads(frame[1])
                if want(message):
                    return message
                self.pending.append(message)
        return None

    def of(self, kind, timeout=10.0):
        return self.wait(lambda m: m["type"] == kind, timeout)

    def apps(self, want, timeout=12.0):
        """The app list of the newest snapshot for which `want(apps by id)` is true.

        A snapshot already read is kept when it matches. Dropping every one
        and waiting for a later list misses a value that will not change again.
        """
        snaps = [m for m in self.pending if m["type"] == "snapshot"]
        if snaps:
            apps = {a["id"]: a for a in snaps[-1]["apps"]}
            if want(apps):
                self.pending = [m for m in self.pending if m["type"] != "snapshot"]
                return apps
        self.pending = [m for m in self.pending if m["type"] != "snapshot"]
        found = self.wait(lambda m: m["type"] == "snapshot" and want({a["id"]: a for a in m["apps"]}), timeout)
        return {a["id"]: a for a in found["apps"]} if found else None

    def job(self, title_part, timeout=25.0):
        """Waits for a job to end; returns (state, lines)."""
        lines = []

        def ended(m):
            if m["type"] == "job" and title_part in m["title"]:
                if m.get("line"):
                    lines.append(m["line"])
                return m["state"] != "running"
            return False

        self.ended = done = self.wait(ended, timeout)
        # The server frees the app a moment after announcing the end.
        time.sleep(0.2)
        return (done["state"] if done else "timeout"), lines


def request(port, method, path, body=None, cookie=None, headers=None):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
    send = dict(headers or {})
    if cookie:
        send["Cookie"] = cookie
    data = None
    if isinstance(body, (bytes, bytearray)):
        data = body
    elif body is not None:
        data = json.dumps(body).encode()
        send["Content-Type"] = "application/json"
    conn.request(method, path, body=data, headers=send)
    response = conn.getresponse()
    raw = response.read()
    try:
        parsed = json.loads(raw)
    except ValueError:
        parsed = raw
    return response.status, parsed, response.getheader("Set-Cookie")


def free_port(host="127.0.0.1"):
    """An unused TCP port on `host`. The HTTP checks use the loopback; a
    published container port has to be free on every interface."""
    with socket.socket() as s:
        s.bind((host, 0))
        return s.getsockname()[1]


def listening(port, timeout=15.0):
    """Waits until the server takes connections. A fixed sleep is too short
    on a machine busy with a build."""
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            socket.create_connection(("127.0.0.1", port), timeout=1).close()
            return
        except OSError:
            time.sleep(0.05)
    raise RuntimeError(f"nothing listens on port {port} after {timeout} seconds")


@contextlib.contextmanager
def demo_hearthd(hearthd, tmp, env, needle, catalog=False, catalog_dir=None):
    """Start `hearthd --demo`, wait until `needle` shows up in its log, and
    stop it afterwards. Yields the port, data directory, and log path."""
    port = free_port()
    data = os.path.join(tmp, "data")
    log_path = os.path.join(tmp, "hearthd.log")
    log = open(log_path, "w")
    command = [hearthd, "--demo", "--bind", f"127.0.0.1:{port}", "--web", os.path.join(ROOT, "web")]
    if catalog or catalog_dir:
        command += ["--catalog", catalog_dir or os.path.join(ROOT, "catalog")]
    command += ["--data", data]
    server = subprocess.Popen(command, stderr=log, env=env)
    try:
        text = ""
        deadline = time.time() + 8
        while time.time() < deadline and needle not in text:
            time.sleep(0.1)
            text = open(log_path).read()
        yield port, data, log_path
    finally:
        server.terminate()
        try:
            server.wait(timeout=5)
        except subprocess.TimeoutExpired:
            server.kill()
            server.wait()
        log.close()


def engine_down_is_reported(hearthd):
    """`FAKE_DOCKER_DOWN=1` is a daemon that is not there. hearthd says so."""
    with tempfile.TemporaryDirectory() as tmp:
        env = os.environ.copy()
        env["FAKE_DOCKER_DOWN"] = "1"
        with demo_hearthd(hearthd, tmp, env, "Docker is not answering") as (_, _, log_path):
            text = open(log_path).read()
            check("a down engine is reported",
                  "Docker is not answering" in text and "Cannot connect to the Docker daemon" in text,
                  text[-500:])


def until(want, seconds=8.0):
    """What `want()` returns, once it is true or the time is over."""
    deadline = time.time() + seconds
    while not (got := want()) and time.time() < deadline:
        time.sleep(0.1)
    return got


def interrupted_jobs(hearthd):
    """hearthd stopped in the middle of a backup and of a restore, and comes
    back before Docker does, as after a power cut. Once Docker answers, the
    backup's app runs again, the restore's folder is back and what it had
    unpacked is kept, and an app the person had stopped stays stopped."""
    with tempfile.TemporaryDirectory() as tmp:
        env = dict(os.environ, HEARTH_BACKUP_CHECK_SECS="1")
        with demo_hearthd(hearthd, tmp, env, "open http") as (_, data, _):
            engine = os.path.join(data, "demo", "docker")
            state_file = os.path.join(engine, "state.json")
            until(lambda: os.path.exists(state_file))
        state = json.load(open(state_file))
        backed_up, stopped = [c for c in state["containers"] if c["running"]][:2]
        for container in (backed_up, stopped):
            container["running"] = False
        with open(state_file, "w") as handle:
            json.dump(state, handle)
        stacks = os.path.join(data, "demo", "stacks")
        for folder, text in (("halfway", "unpacked"), ("halfway.before-restore", "original")):
            os.makedirs(os.path.join(stacks, folder))
            with open(os.path.join(stacks, folder, "note.txt"), "w") as handle:
                handle.write(text)
        journal = os.path.join(data, "job-journal.json")
        with open(journal, "w") as handle:
            json.dump({backed_up["name"]: {"job": "backup", "stopped": [backed_up["id"]]},
                       "halfway": {"job": "replacing", "stopped": [], "bases": [stacks]}}, handle)
        down = os.path.join(engine, "down")
        open(down, "w").close()

        def runs(container):
            return next(c["running"] for c in json.load(open(state_file))["containers"] if c["id"] == container["id"])

        with demo_hearthd(hearthd, tmp, env, "Docker is not answering") as (_, _, log_path):
            time.sleep(2)
            check("jobs that were cut short are kept on record while Docker is down",
                  len(json.load(open(journal))) == 2 and not runs(backed_up), open(journal).read())
            os.remove(down)
            until(lambda: json.load(open(journal)) == {}, 20)
            said = open(log_path).read()[-1500:]
            check("an app a cut-short backup had stopped is started once Docker answers", runs(backed_up), said)
            check("an app the person had stopped stays stopped", not runs(stopped), said)
            kept = [f for f in os.listdir(stacks) if f.startswith("halfway.interrupted-restore-")]
            check("a cut-short restore puts the old folder back and keeps what it had unpacked",
                  open(os.path.join(stacks, "halfway", "note.txt")).read() == "original" and len(kept) == 1
                  and open(os.path.join(stacks, kept[0], "note.txt")).read() == "unpacked"
                  and not os.path.exists(os.path.join(stacks, "halfway.before-restore")), (os.listdir(stacks), said))
            check("and each is dealt with once", json.load(open(journal)) == {}, open(journal).read())


def engine_too_old_then_recovers(hearthd):
    """An API below 1.41 lists nothing and refuses changes, then the poll
    picks up a newer version without restarting hearthd."""
    with tempfile.TemporaryDirectory() as tmp:
        env = os.environ.copy()
        env["FAKE_DOCKER_API"] = "1.40"
        with demo_hearthd(hearthd, tmp, env, "too old", catalog=True) as (port, data, log_path):
            deadline = time.time() + 8
            while time.time() < deadline:
                try:
                    socket.create_connection(("127.0.0.1", port), 0.2).close()
                    break
                except OSError:
                    time.sleep(0.1)
            status, _, set_cookie = request(port, "POST", "/api/setup", {"password": PASSWORD})
            cookie = (set_cookie or "").split(";")[0]
            check("an old engine still accepts a login", status == 200 and cookie.startswith("hearth_session="), status)
            ws = Socket(port, cookie)
            ws.of("hello")
            apps = ws.apps(lambda a: len(a) == 0, 5)
            check("an old engine lists no apps", apps == {})
            ws.send({"type": "install", "id": "uptimekuma", "compose": "services:\n  web:\n    image: busybox\n"})
            error = ws.of("error")
            check("install is refused while the engine is too old",
                  error and "nothing was installed" in error["text"] and "1.41" in error["text"], error)
            ws.send({"type": "save_compose", "id": "uptimekuma", "text": "services:\n  web:\n    image: busybox\n"})
            error = ws.of("error")
            check("saving is refused while the engine is too old",
                  error and "nothing was saved" in error["text"] and "too old" in error["text"], error)
            api_file = os.path.join(data, "demo", "docker", "api")
            os.makedirs(os.path.dirname(api_file), exist_ok=True)
            with open(api_file, "w") as handle:
                handle.write("1.47\n")
            recovered = ws.apps(lambda a: "jellyfin" in a, 12)
            check("the app list recovers once the engine is new enough", recovered is not None and len(recovered) >= 8,
                  recovered and sorted(recovered))
            text = open(log_path).read()
            check("an old engine is reported once", text.count("too old") == 1, text[-800:])
            ws.sock.close()


def open_url(app, host="box"):
    """scheme://host:port plus the index path. Mirrors hearth_proto::open_url,
    including its http default for a missing scheme."""
    return f"{app.get('scheme') or 'http'}://{host}:{app.get('port')}{app.get('index') or ''}"


def docker_arch():
    return {
        "x86_64": "amd64",
        "aarch64": "arm64",
        "armv7l": "arm",
        "armv6l": "arm",
    }.get(platform.machine(), platform.machine())


def catalog_identity(hearthd):
    """The install id is the compose name, the store id is x-casaos.id, and
    the open URL is scheme, port_map and index. An app built for another
    architecture stays listed and cannot be installed."""
    host = docker_arch()
    other = "arm64" if host != "arm64" else "amd64"
    sample = os.path.join(ROOT, "crates", "hearthd", "tests", "fixtures", "sample.docker-compose.yaml")
    with tempfile.TemporaryDirectory() as tmp:
        apps = os.path.join(tmp, "catalog", "Apps")
        official = os.path.join(apps, "NotTheName")
        os.makedirs(official)
        shutil.copy(sample, os.path.join(official, "docker-compose.yml"))
        example = os.path.join(apps, "Example")
        os.makedirs(example)
        with open(os.path.join(example, "docker-compose.yml"), "w") as handle:
            handle.write(
                "name: exampleapp\n"
                "services:\n"
                "  web:\n"
                "    image: example/app:1\n"
                "    ports:\n"
                "      - \"8443:8443\"\n"
                "x-casaos:\n"
                "  id: Com.Example.MyApp\n"
                "  main: web\n"
                "  index: /admin\n"
                "  port_map: \"8443\"\n"
                "  scheme: https\n"
                "  title:\n"
                "    en_US: Example\n"
                "  tagline:\n"
                "    en_us: A sample with a store id.\n"
                "  version: \"1.2.3\"\n"
                "  architectures:\n"
                f"    - {host}\n"
                "  tips:\n"
                "    before_install:\n"
                "      en_US: Use a strong password.\n"
            )
        beta = os.path.join(apps, "Beta")
        os.makedirs(beta)
        with open(os.path.join(beta, "docker-compose.yml"), "w") as handle:
            handle.write(
                "name: alpha-new\n"
                "services:\n"
                "  web:\n"
                "    image: example/alpha:1\n"
                "x-casaos:\n"
                "  title: Alpha\n"
                "  port_map: \"9\"\n"
            )
        elsewhere = os.path.join(apps, "Elsewhere")
        os.makedirs(elsewhere)
        with open(os.path.join(elsewhere, "docker-compose.yml"), "w") as handle:
            handle.write(
                "name: otherarch\n"
                "services:\n"
                "  web:\n"
                "    image: example/other:1\n"
                "x-casaos:\n"
                "  title: Other\n"
                "  tagline: Wrong machine.\n"
                "  port_map: \"9\"\n"
                "  architectures:\n"
                f"    - {other}\n"
            )
        with demo_hearthd(hearthd, tmp, os.environ.copy(), "Docker API", catalog_dir=os.path.join(tmp, "catalog")) as (port, data, _):
            deadline = time.time() + 8
            while time.time() < deadline:
                try:
                    socket.create_connection(("127.0.0.1", port), 0.2).close()
                    break
                except OSError:
                    time.sleep(0.1)
            status, _, set_cookie = request(port, "POST", "/api/setup", {"password": PASSWORD})
            cookie = (set_cookie or "").split(";")[0]
            check("a catalog of compose names accepts a login", status == 200 and cookie.startswith("hearth_session="), status)
            ws = Socket(port, cookie)
            ws.of("hello")
            ws.send({"type": "store"})
            store = ws.of("store")
            catalog = {a["id"]: a for a in store["apps"]} if store else {}
            syn = catalog.get("syncthing") or {}
            fits = host in ("amd64", "arm", "arm64")
            check("the official sample is keyed by its compose name and opens at its index",
                  set(catalog) == {"syncthing", "exampleapp", "otherarch", "alpha-new"}
                  and syn.get("name") == "Syncthing" and syn.get("store_id") is None
                  and open_url(syn) == "http://box:8384/" and not syn.get("installed")
                  and (not syn.get("unavailable")) == fits, syn)
            ex = catalog.get("exampleapp") or {}
            check("a store id and the open URL come from x-casaos",
                  ex.get("store_id") == "com.example.myapp" and open_url(ex) == "https://box:8443/admin"
                  and ex.get("tips") == "Use a strong password." and not ex.get("unavailable")
                  and not ex.get("installed"), ex)
            oth = catalog.get("otherarch") or {}
            check("an app for another architecture stays listed and uninstalled",
                  not oth.get("installed") and host in (oth.get("unavailable") or "")
                  and other in (oth.get("unavailable") or ""), oth)
            ws.send({"type": "install", "id": "otherarch", "compose": "services:\n  web:\n    image: example/other:1\n"})
            error = ws.of("error")
            check("installing that app is refused with the reason",
                  error and "only runs on" in error["text"] and host in error["text"] and other in error["text"], error)
            ws.send({"type": "get_compose", "id": "exampleapp", "store": True})
            compose = ws.of("compose")
            ws.send({"type": "install", "id": "exampleapp", "compose": compose["text"] if compose else ""})
            state, _ = ws.job("Installing Example")
            installed = ws.apps(lambda a: a.get("exampleapp", {}).get("state") == "running")
            app = installed and installed["exampleapp"]
            check("the installed app opens with its scheme and index",
                  state == "done" and app and open_url(app) == "https://box:8443/admin", app)
            ws.send({"type": "install", "id": "notthename", "compose": "services:\n  web:\n    image: linuxserver/syncthing:1\n"})
            error = ws.of("error")
            check("an install message that uses the older folder name is refused",
                  error and "notthename" in error["text"] and "syncthing" in error["text"]
                  and "older folder" in error["text"], error)
            legacy = os.path.join(data, "demo", "stacks", "notthename")
            os.makedirs(legacy, exist_ok=True)
            with open(os.path.join(legacy, "compose.yaml"), "w") as handle:
                handle.write("name: syncthing\nservices:\n  web:\n    image: linuxserver/syncthing:1\n")
            ws.send({"type": "store"})
            store = ws.of("store")
            catalog = {a["id"]: a for a in store["apps"]} if store else {}
            row = catalog.get("notthename") or {}
            check("an older folder install is the same app",
                  "syncthing" not in catalog and row.get("installed") and row.get("name") == "Syncthing", row)
            ws.send({"type": "install", "id": "syncthing", "compose": "services:\n  web:\n    image: linuxserver/syncthing:1\n"})
            error = ws.of("error")
            check("installing it again under the compose name is refused",
                  error and "notthename" in error["text"] and "second copy" in error["text"], error)
            ws.send({"type": "install", "id": "notthename", "compose": "services:\n  web:\n    image: linuxserver/syncthing:1\n"})
            error = ws.of("error")
            check("an older folder that is already installed is refused as installed",
                  error and "already installed" in error["text"], error)
            unrelated = os.path.join(data, "demo", "stacks", "beta")
            os.makedirs(unrelated, exist_ok=True)
            with open(os.path.join(unrelated, "compose.yaml"), "w") as handle:
                handle.write("name: otherapp\nservices:\n  web:\n    image: example/otherapp:1\n")
            ws.send({"type": "store"})
            store = ws.of("store")
            catalog = {a["id"]: a for a in store["apps"]} if store else {}
            ids = [a["id"] for a in store["apps"]] if store else []
            alpha = catalog.get("alpha-new") or {}
            check("a different app in the old folder is not this app",
                  len(ids) == len(set(ids)) and alpha.get("name") == "Alpha" and not alpha.get("installed"),
                  catalog)
            ws.send({"type": "get_compose", "id": "alpha-new", "store": True})
            compose = ws.of("compose")
            ws.send({"type": "install", "id": "alpha-new", "compose": compose["text"] if compose else ""})
            state, _ = ws.job("Installing Alpha")
            check("installing it is not blocked by that other folder", state == "done", state)
            ws.sock.close()


def login(port):
    """Waits for the port, sets the password, and opens a socket."""
    deadline = time.time() + 8
    while time.time() < deadline:
        try:
            socket.create_connection(("127.0.0.1", port), 0.2).close()
            break
        except OSError:
            time.sleep(0.1)
    status, _, set_cookie = request(port, "POST", "/api/setup", {"password": PASSWORD})
    cookie = (set_cookie or "").split(";")[0]
    ws = Socket(port, cookie)
    ws.cookie = cookie
    ws.of("hello")
    return status, ws


GPU_APP = (
    "name: gpuapp\n"
    "services:\n"
    "  web:\n"
    "    image: example/gpu:1\n"
    "    deploy:\n"
    "      resources:\n"
    "        reservations:\n"
    "          devices:\n"
    "            - driver: nvidia\n"
    "              count: 1\n"
    "              capabilities: [gpu]\n"
    "x-casaos:\n"
    "  title: GPU App\n"
    "  port_map: \"9\"\n"
)
PLAIN_APP = (
    "name: plainapp\n"
    "services:\n"
    "  web:\n"
    "    image: example/plain:1\n"
    "x-casaos:\n"
    "  title: Plain App\n"
    "  port_map: \"9\"\n"
)


def engine_routing(hearthd):
    """With Kiri as the main engine, a plain file runs on Kiri and a GPU file
    goes to Docker Engine on the fallback socket, or is refused when that
    socket is not Docker Engine. The store says so before install."""
    for fallback_up in (True, False):
        with tempfile.TemporaryDirectory() as tmp:
            for folder, text in (("Gpu", GPU_APP), ("Plain", PLAIN_APP)):
                os.makedirs(os.path.join(tmp, "catalog", "Apps", folder))
                with open(os.path.join(tmp, "catalog", "Apps", folder, "docker-compose.yml"), "w") as handle:
                    handle.write(text)
            env = os.environ.copy()
            env["FAKE_DOCKER_ENGINE"] = "kiri"
            if not fallback_up:
                env["FAKE_DOCKER_FALLBACK_DOWN"] = "1"
            with demo_hearthd(hearthd, tmp, env, "Docker API", catalog_dir=os.path.join(tmp, "catalog")) as (port, data, log_path):
                status, ws = login(port)
                text = open(log_path).read()
                check(f"Kiri is named at start (fallback up: {fallback_up})", "(Kiri)" in text, text[-400:])
                ws.send({"type": "store"})
                store = ws.of("store")
                catalog = {a["id"]: a for a in store["apps"]} if store else {}
                gpu, plain = catalog.get("gpuapp") or {}, catalog.get("plainapp") or {}
                check("a plain file has no engine note", not plain.get("engine_note") and not plain.get("unavailable"), plain)
                if fallback_up:
                    check("the store says Docker Engine will run a GPU file",
                          "GPU" in gpu.get("engine_note", "") and "Docker Engine will run it" in gpu["engine_note"]
                          and not gpu.get("unavailable"), gpu)
                    ws.send({"type": "install", "id": "gpuapp", "compose": GPU_APP})
                    state, _ = ws.job("Installing GPU App")
                    ws.send({"type": "install", "id": "plainapp", "compose": PLAIN_APP})
                    plain_state, _ = ws.job("Installing Plain App")
                    apps = ws.apps(lambda a: a.get("gpuapp", {}).get("state") == "running"
                                   and a.get("plainapp", {}).get("state") == "running")
                    check("the GPU file runs on Docker Engine and the plain one on Kiri",
                          state == "done" and plain_state == "done" and apps
                          and apps["gpuapp"].get("engine") == "docker" and apps["plainapp"].get("engine") == "kiri",
                          apps and {k: v.get("engine") for k, v in apps.items()})
                    fallback_state = json.load(open(os.path.join(data, "demo", "docker-fallback", "state.json")))
                    main_state = json.load(open(os.path.join(data, "demo", "docker", "state.json")))
                    names = lambda st: {c["name"] for c in st["containers"]}
                    check("each app was created on its own engine only",
                          "gpuapp-web-1" in names(fallback_state) and "gpuapp-web-1" not in names(main_state)
                          and "plainapp-web-1" in names(main_state) and "plainapp-web-1" not in names(fallback_state),
                          (names(main_state), names(fallback_state)))
                    ws.send({"type": "set_app", "id": "gpuapp", "running": False})
                    stopped = ws.apps(lambda a: a.get("gpuapp", {}).get("state") == "stopped")
                    check("stopping the GPU app goes to Docker Engine", stopped is not None, stopped and stopped.get("gpuapp"))
                    ws.send({"type": "save_compose", "id": "plainapp", "text": PLAIN_APP.replace(
                        "    image: example/plain:1\n", "    image: example/plain:1\n    gpus: all\n")})
                    error = ws.of("error")
                    check("a Kiri app cannot be edited into a file Kiri refuses",
                          error and "runs on Kiri" in error["text"], error)
                else:
                    check("a GPU file cannot be installed when Docker Engine is not answering",
                          "GPU" in gpu.get("unavailable", "") and "not answering" in gpu["unavailable"], gpu)
                    ws.send({"type": "install", "id": "gpuapp", "compose": GPU_APP})
                    error = ws.of("error")
                    check("installing it is refused with the reason",
                          error and "not answering" in error["text"], error)
                    check("nothing was written for the refused file",
                          not os.path.exists(os.path.join(data, "demo", "stacks", "gpuapp")))
                ws.sock.close()


def store_sources(hearthd):
    """A folder added as a store lists its apps beside the bundled catalog.
    The same compose name from two stores is one row naming both, a new app
    installs from the added store, and the bundled catalog stays."""
    with tempfile.TemporaryDirectory() as tmp:
        extra = os.path.join(tmp, "extra-store")
        for folder, text in (
            ("Jellyfin", "name: jellyfin\nservices:\n  web:\n    image: example/other-jellyfin:1\nx-casaos:\n  title: Jellyfin\n"),
            ("Whoogle", "name: whoogle\nservices:\n  web:\n    image: example/whoogle:1\nx-casaos:\n  title: Whoogle\n  category: media\n  port_map: \"5000\"\n"),
        ):
            os.makedirs(os.path.join(extra, "Apps", folder))
            with open(os.path.join(extra, "Apps", folder, "docker-compose.yml"), "w") as handle:
                handle.write(text)
        with open(os.path.join(extra, "recommend-list.json"), "w") as handle:
            handle.write('[{"appid": "whoogle"}]')
        with open(os.path.join(extra, "category-list.json"), "w") as handle:
            handle.write('[{"name": "Media", "font": "play", "description": "Media Apps"}]')
        with demo_hearthd(hearthd, tmp, os.environ.copy(), "Docker API", catalog=True) as (port, data, _):
            status, ws = login(port)
            ws.send({"type": "add_source", "location": "http://example.com/main.zip"})
            error = ws.of("error")
            check("a plain-http store is refused", error and "https" in error["text"], error)
            ws.send({"type": "add_source", "location": "relative/path"})
            error = ws.of("error")
            check("a relative path is refused", error is not None, error)
            ws.send({"type": "add_source", "location": extra})
            store = ws.of("store")
            apps = {a["id"]: a for a in store["apps"]} if store else {}
            sources = store["sources"] if store else []
            check("a folder store is listed after the bundled one",
                  [s["name"] for s in sources] == ["Hearth", "extra-store"] and sources[0]["builtin"]
                  and not sources[1]["builtin"] and sources[1]["apps"] == 1, sources)
            whoogle = apps.get("whoogle") or {}
            check("its new app appears, recommended, in the store's own category spelling",
                  whoogle.get("sources") == ["extra-store"] and whoogle.get("recommended")
                  and whoogle.get("category") == "Media", whoogle)
            jelly = [a for a in store["apps"] if a["id"] == "jellyfin"] if store else []
            check("the same compose name is one row naming both stores",
                  len(jelly) == 1 and jelly[0]["sources"] == ["Hearth", "extra-store"], jelly)
            ws.send({"type": "get_compose", "id": "jellyfin", "store": True})
            compose = ws.of("compose")
            check("install uses the first store's file",
                  compose and "other-jellyfin" not in compose["text"], compose and compose["text"][:80])
            ws.send({"type": "add_source", "location": extra})
            error = ws.of("error")
            check("a store cannot be added twice", error and "already" in error["text"], error)
            ws.send({"type": "get_compose", "id": "whoogle", "store": True})
            compose = ws.of("compose")
            ws.send({"type": "install", "id": "whoogle", "compose": compose["text"] if compose else ""})
            state, _ = ws.job("Installing Whoogle")
            check("an app from an added store installs", state == "done", state)
            ws.send({"type": "remove_source", "id": 0})
            error = ws.of("error")
            check("the bundled catalog cannot be removed", error and "bundled" in error["text"], error)
            ws.send({"type": "remove_source", "id": sources[1]["id"] if len(sources) > 1 else -1})
            store = ws.of("store")
            check("removing the store drops its apps and keeps installed ones",
                  store and len(store["sources"]) == 1 and not any(a["id"] == "whoogle" for a in store["apps"])
                  and os.path.exists(os.path.join(data, "demo", "stacks", "whoogle")),
                  store and [a["id"] for a in store["apps"]])
            ws.sock.close()


def install_checks(hearthd):
    """An official-style file installs unchanged: a bind under the data root
    is created, a missing path elsewhere, a taken port and Docker's socket on
    Kiri are refused before anything is written, an unhealthy container
    fails the install, and removing with data deletes the app's own folder
    under the data root but never the root."""
    with tempfile.TemporaryDirectory() as tmp:
        data_root = os.path.join(tmp, "data", "demo", "DATA")
        nowhere = os.path.join(tmp, "nowhere", "config")
        extra = os.path.join(tmp, "extra-store")
        files = {
            "DataApp": "name: dataapp\nservices:\n  web:\n    image: example/data:1\n    volumes:\n"
                       f"      - {data_root}/AppData/$AppID/config:/config\n"
                       f"      - {data_root}/Media:/media\n"
                       "x-casaos:\n  title: Data App\n",
            "BadBind": f"name: badbind\nservices:\n  web:\n    image: example/bad:1\n    volumes:\n      - {nowhere}:/config\n"
                       "x-casaos:\n  title: Bad Bind\n",
            "SockApp": "name: sockapp\nservices:\n  web:\n    image: example/sock:1\n    volumes:\n"
                       "      - /var/run/docker.sock:/var/run/docker.sock\nx-casaos:\n  title: Sock App\n",
            "PortApp": "name: portapp\nservices:\n  web:\n    image: example/port:1\n    ports:\n      - \"8096:8096\"\n"
                       "x-casaos:\n  title: Port App\n",
            "SickApp": "name: sickapp\nservices:\n  web:\n    image: example/unhealthy:1\nx-casaos:\n  title: Sick App\n",
        }
        for folder, text in files.items():
            os.makedirs(os.path.join(extra, "Apps", folder))
            with open(os.path.join(extra, "Apps", folder, "docker-compose.yml"), "w") as handle:
                handle.write(text)
        env = os.environ.copy()
        env["FAKE_DOCKER_ENGINE"] = "kiri"
        env["HEARTH_BACKUP_CHECK_SECS"] = "1"
        with demo_hearthd(hearthd, tmp, env, "Docker API", catalog=True) as (port, data, _):
            status, ws = login(port)
            stacks = os.path.join(data, "demo", "stacks")
            ws.send({"type": "add_source", "location": extra})
            ws.of("store")
            ws.send({"type": "install", "id": "dataapp", "compose": files["DataApp"]})
            state, _ = ws.job("Installing Data App")
            compose_path = os.path.join(stacks, "dataapp", "compose.yaml")
            written = open(compose_path).read() if os.path.exists(compose_path) else ""
            check("a file that binds $AppID under the data root installs unchanged",
                  state == "done" and written == files["DataApp"], (state, written))
            check("its bind folders under the data root were created",
                  os.path.isdir(os.path.join(data_root, "AppData", "dataapp", "config"))
                  and os.path.isdir(os.path.join(data_root, "Media")))
            for app, needle in (("badbind", nowhere), ("sockapp", "/var/run/docker.sock"), ("portapp", "8096")):
                title = next(k for k in files if k.lower() == app)
                ws.send({"type": "install", "id": app, "compose": files[title]})
                error = ws.of("error")
                check(f"{app} is refused before anything is written, naming {needle}",
                      error and needle in error["text"] and not os.path.exists(os.path.join(stacks, app)), error)
            check("the missing path outside the data root was not created", not os.path.exists(nowhere))
            ws.send({"type": "install", "id": "sickapp", "compose": files["SickApp"]})
            state, _ = ws.job("Installing Sick App")
            check("a container that stays unhealthy fails the install", state == "failed", state)
            data_backups(ws, data, data_root)
            root_only_folders(ws, data, data_root)
            ws.send({"type": "remove", "id": "dataapp", "delete_data": True})
            state, _ = ws.job("Removing Data App")
            check("removing with data deletes the app's folder under the data root, not shared ones or the root",
                  state == "done" and not os.path.exists(os.path.join(data_root, "AppData", "dataapp"))
                  and os.path.isdir(os.path.join(data_root, "Media")) and os.path.isdir(data_root), state)
            ws.sock.close()


def data_backups(ws, data, data_root):
    """dataapp keeps its data in <data root>/AppData/dataapp. A backup holds
    that folder too, a restore brings it back or leaves both folders as they
    were, and a scheduled backup that fails is an alert until one works."""
    import sqlite3
    folder = os.path.join(data, "backups")
    stacks = os.path.join(data, "demo", "stacks")
    compose_path = os.path.join(stacks, "dataapp", "compose.yaml")
    app_data = os.path.join(data_root, "AppData")
    notes = os.path.join(app_data, "dataapp", "config", "notes.db")

    def write(text):
        with open(notes, "w") as handle:
            handle.write(text)

    def left_over():
        return [os.path.join(base, n) for base in (stacks, app_data) for n in os.listdir(base) if "restore" in n]

    def alerts(want):
        snap = ws.wait(lambda m: m["type"] == "snapshot" and want([a for a in m["alerts"] if a["key"] == "backup:dataapp"]))
        return snap and snap["alerts"]

    write("before")
    ws.send({"type": "backup", "id": "dataapp"})
    notice = ws.wait(lambda m: m["type"] in ("notice", "error") and "ack" in m["text"])
    state, lines = ws.job("Backing up Data App")
    names = sorted(os.listdir(folder)) if os.path.isdir(folder) else []
    check("a backup also holds the app's folder under the data root", state == "done" and len(names) == 2
          and names[0].endswith(".data.tar.gz") and names[1].endswith(".tar.gz")
          and all(os.stat(os.path.join(folder, n)).st_mode & 0o777 == 0o600 for n in names), (state, lines, names))
    check("a backup says which folders it does not hold", notice and "Not in the backup: /srv/dataapp-web-1." in notice["text"], notice)
    if len(names) != 2:
        return
    archive = names[1]

    write("after")
    ws.send({"type": "restore", "id": "dataapp", "file": archive})
    state, lines = ws.job("Restoring Data App")
    check("a restore brings that folder back too", state == "done" and open(notes).read() == "before" and not left_over(), (state, lines[-1:], left_over()))

    # A backup whose app does not start: both folders stay as they were.
    write("after")
    original = open(compose_path).read()
    with tempfile.TemporaryDirectory() as work:
        os.makedirs(os.path.join(work, "dataapp"))
        with open(os.path.join(work, "dataapp", "compose.yaml"), "w") as handle:
            handle.write(original.replace("example/data", "example/will-fail"))
        subprocess.run(["tar", "-czf", os.path.join(folder, "dataapp-20200101-000001.tar.gz"), "-C", work, "dataapp"], check=True)
    shutil.copy(os.path.join(folder, names[0]), os.path.join(folder, "dataapp-20200101-000001.data.tar.gz"))
    ws.send({"type": "restore", "id": "dataapp", "file": "dataapp-20200101-000001.tar.gz"})
    state, lines = ws.job("Restoring Data App")
    running = ws.apps(lambda a: a["dataapp"]["state"] == "running")
    check("a restore that does not start puts both folders back", state == "failed" and open(notes).read() == "after"
          and open(compose_path).read() == original and running is not None and not left_over(), (state, lines[-1:], left_over()))

    # A data archive that is not whole: nothing is swapped.
    with open(os.path.join(folder, "dataapp-20200101-000001.data.tar.gz"), "w") as handle:
        handle.write("not an archive")
    ws.send({"type": "restore", "id": "dataapp", "file": "dataapp-20200101-000001.tar.gz"})
    state, lines = ws.job("Restoring Data App")
    check("a broken data archive leaves both folders as they were", state == "failed" and open(notes).read() == "after"
          and open(compose_path).read() == original and not left_over(), (state, lines[-1:], left_over()))
    os.unlink(os.path.join(folder, "dataapp-20200101-000001.data.tar.gz"))
    os.unlink(os.path.join(folder, "dataapp-20200101-000001.tar.gz"))

    # A backup from before data was included leaves the data alone, and says so.
    shutil.copy(os.path.join(folder, archive), os.path.join(folder, "dataapp-20200101-000002.tar.gz"))
    ws.pending = [m for m in ws.pending if m["type"] != "notice"]
    ws.send({"type": "restore", "id": "dataapp", "file": "dataapp-20200101-000002.tar.gz"})
    notice = ws.wait(lambda m: m["type"] == "notice" and "Restoring" in m["text"])
    state, _ = ws.job("Restoring Data App")
    check("a backup without that folder leaves it alone and says so", state == "done" and open(notes).read() == "after"
          and notice and "does not hold" in notice["text"], notice)

    def due():
        time.sleep(1.1)
        db = sqlite3.connect(os.path.join(data, "hearth.db"))
        db.execute("UPDATE backup_schedules SET last = last - 2 * 86400")
        db.commit()
        db.close()

    # Unreadable even for the root container, whose image is not there.
    no_image = os.path.join(data, "demo", "docker", "no-image")
    had = sorted(os.listdir(folder))
    ws.send({"type": "set_backup_schedule", "id": "dataapp", "every": "daily"})
    ws.wait(lambda m: m["type"] == "backups" and m["every"] == "daily")
    os.chmod(notes, 0)
    open(no_image, "w").close()
    due()
    state, _ = ws.job("Backing up Data App")
    raised = alerts(lambda found: found)
    check("a scheduled backup that fails is an alert, and leaves no half archive", state == "failed" and raised
          and "Data App" in str(raised) and sorted(os.listdir(folder)) == had, (state, raised, sorted(os.listdir(folder))))
    ws.pending = [m for m in ws.pending if m["type"] != "snapshot"]
    ws.send({"type": "dismiss_alerts", "keys": ["backup:dataapp"]})
    put_away = alerts(lambda found: found and found[0]["dismissed"])
    check("an alert can be dismissed", put_away is not None, raised)
    ws.pending = [m for m in ws.pending if m["type"] != "snapshot"]
    time.sleep(5)
    ws.pending = []
    after = alerts(lambda found: found)
    check("and stays dismissed", after and all(a["dismissed"] for a in after if a["key"] == "backup:dataapp"), after)
    ws.send({"type": "restore_alerts", "keys": ["backup:dataapp"]})
    check("and can be shown again", alerts(lambda found: found and not found[0]["dismissed"]) is not None)
    running = ws.apps(lambda a: a["dataapp"]["state"] == "running")
    check("the app runs again after a failed backup", running is not None)
    os.unlink(no_image)
    os.chmod(notes, 0o644)
    ws.pending = [m for m in ws.pending if m["type"] != "snapshot"]
    due()
    state, lines = ws.job("Backing up Data App")
    check("the next one that works resolves it", state == "done" and alerts(lambda found: not found) is not None, (state, lines))
    ws.send({"type": "set_backup_schedule", "id": "dataapp", "every": "off"})
    ws.wait(lambda m: m["type"] == "backups" and m["every"] == "off")


def root_only_folders(ws, data, data_root):
    """Files a container wrote as another user stand in the way of hearthd,
    which works as `hearth`. Here chmod makes them refuse it; fake-docker's
    `run` is root over this user's files, as the real container is over
    everyone's. The folder Hearth may not write gets the app's folder made
    in a container, given to the data folder's owner; without the image
    that says what is missing; and removing with data finishes there."""
    app_data = os.path.join(data_root, "AppData")
    no_image = os.path.join(data, "demo", "docker", "no-image")

    def file(app):
        return f"name: {app}\nservices:\n  web:\n    image: example/{app}:1\n    volumes:\n      - {app_data}/{app}/config:/config\n"

    os.chmod(app_data, 0o555)
    try:
        open(no_image, "w").close()
        ws.send({"type": "install_custom", "name": "", "text": file("noimage")})
        state, lines = ws.job("Creating folders for Noimage")
        check("a folder only root may create, without the image, fails saying the image is needed once",
              state == "failed" and any("could not be downloaded" in l and "needed only once" in l for l in lines)
              and not os.path.exists(os.path.join(app_data, "noimage")), lines[-1:])
        os.unlink(no_image)

        ws.send({"type": "install_custom", "name": "", "text": file("rootapp")})
        made, _ = ws.job("Creating folders for Rootapp")
        state, _ = ws.job("Installing Rootapp")
        config = os.path.join(app_data, "rootapp", "config")
        check("a folder only root may create is created as root and given to the data folder's owner",
              made == "done" and state == "done" and os.path.isdir(config)
              and os.stat(config).st_uid == os.stat(data).st_uid, (made, state))

        ws.send({"type": "remove", "id": "rootapp", "delete_data": True})
        removed = ws.wait(lambda m: m["type"] == "event" and "Rootapp" in m["text"]
                          and ("were removed" in m["text"] or "could not be deleted" in m["text"]), 25)
        check("removing with data deletes as root what the plain delete could not",
              removed and "its data were removed" in removed["text"]
              and not os.path.exists(os.path.join(app_data, "rootapp")), removed)
    finally:
        os.chmod(app_data, 0o755)


def custom_install(hearthd):
    """A pasted `docker run` line is shown as a compose file and installs;
    a pasted compose file installs as written; a clone offers the app's file
    under a new name; `--privileged` and a taken name are refused."""
    with tempfile.TemporaryDirectory() as tmp:
        with demo_hearthd(hearthd, tmp, os.environ.copy(), "Docker API", catalog=True) as (port, data, _):
            status, ws = login(port)
            stacks = os.path.join(data, "demo", "stacks")
            line = "docker run -d --name whoami -p 8000:80 -e TZ=UTC --restart unless-stopped traefik/whoami:v1"
            ws.send({"type": "preview_custom", "name": "", "text": line})
            preview = ws.of("compose")
            check("a run line is previewed as a compose file named after --name",
                  preview and preview["id"] == "whoami" and "image: traefik/whoami:v1" in preview["text"]
                  and "8000:80" in preview["text"] and not os.path.exists(os.path.join(stacks, "whoami")), preview)
            ws.send({"type": "install_custom", "name": "whoami", "text": preview["text"] if preview else ""})
            state, _ = ws.job("Installing")
            apps = ws.apps(lambda a: a.get("whoami", {}).get("state") == "running")
            check("the previewed file installs and runs", state == "done" and apps is not None, state)
            pasted = "name: notes\nservices:\n  web:\n    image: example/notes:1\n    volumes:\n      - ./data:/data\n"
            ws.send({"type": "install_custom", "name": "", "text": pasted})
            state, _ = ws.job("Installing")
            written = os.path.join(stacks, "notes", "compose.yaml")
            check("a pasted compose file installs as written, named by its own name:",
                  state == "done" and os.path.exists(written) and open(written).read() == pasted, state)
            ws.send({"type": "preview_custom", "name": "", "text": "docker run --privileged nginx"})
            error = ws.of("error")
            check("--privileged is refused with the reason", error and "--privileged" in error["text"], error)
            ws.send({"type": "install_custom", "name": "whoami", "text": pasted})
            error = ws.of("error")
            check("a name already in use is refused", error and "already an app" in error["text"], error)
            ws.send({"type": "clone_app", "id": "notes", "name": "notes copy"})
            clone = ws.of("compose")
            check("a clone offers the app's own file under the new name",
                  clone and clone["id"] == "notes-copy" and clone["text"] == pasted, clone)
            ws.send({"type": "install_custom", "name": "notes-copy", "text": clone["text"] if clone else ""})
            state, _ = ws.job("Installing")
            apps = ws.apps(lambda a: a.get("notes-copy", {}).get("state") == "running"
                           and a.get("notes", {}).get("state") == "running")
            check("the clone runs beside the original", state == "done" and apps is not None, state)
            ws.sock.close()


TINY = "name: tiny\nservices:\n  web:\n    image: example/tiny:{tag}\nx-casaos:\n  title: Tiny\n"


def store_updates(hearthd):
    """A store whose file changes offers an update that writes its new
    file; an app whose file the admin edited is not overwritten; and a CLI
    without buildx is named when checking images."""
    with tempfile.TemporaryDirectory() as tmp:
        store_file = os.path.join(tmp, "tiny-store", "Apps", "Tiny", "docker-compose.yml")
        os.makedirs(os.path.dirname(store_file))
        write = lambda tag: open(store_file, "w").write(TINY.format(tag=tag))
        write(1)
        env = os.environ.copy()
        env["FAKE_DOCKER_NO_BUILDX"] = "1"
        with demo_hearthd(hearthd, tmp, env, "Docker API", catalog=True) as (port, data, _):
            status, ws = login(port)
            installed = os.path.join(data, "demo", "stacks", "tiny", "compose.yaml")
            ws.send({"type": "add_source", "location": os.path.join(tmp, "tiny-store")})
            ws.of("store")
            ws.send({"type": "install", "id": "tiny", "compose": TINY.format(tag=1)})
            state, _ = ws.job("Installing Tiny")
            check("the tiny store app installs", state == "done", state)
            ws.send({"type": "check_updates"})
            buildx = ws.wait(lambda m: m["type"] == "event" and "buildx" in m["text"], 15)
            check("a CLI without buildx is named, not taken as up to date", buildx is not None, buildx)
            apps = ws.apps(lambda a: "tiny" in a)
            check("an unchanged store file is not an update", apps and not apps["tiny"]["update"], apps and apps["tiny"])
            write(2)
            ws.send({"type": "check_updates"})
            ws.send({"type": "check_updates"})
            flagged = ws.apps(lambda a: a.get("tiny", {}).get("update"), 15)
            check("a changed store file makes the app updatable", flagged is not None)
            ready = lambda m: m["type"] == "event" and "ready for" in m["text"]
            said = [ws.wait(ready, seconds) for seconds in (10, 3)]
            check("two looks at once say so once", said[0] and said[1] is None, said)
            ws.send({"type": "update", "id": "tiny"})
            state, _ = ws.job("Updating Tiny")
            done = ws.wait(lambda m: m["type"] == "event" and "store's new compose file" in m["text"], 10)
            check("updating writes the store's new file and says so",
                  state == "done" and open(installed).read() == TINY.format(tag=2) and done is not None, state)
            cleared = ws.apps(lambda a: "tiny" in a and not a["tiny"]["update"], 15)
            check("after the update the app is current", cleared is not None)
            write(3)
            edited = TINY.format(tag=2) + "# my change\n"
            ws.send({"type": "save_compose", "id": "tiny", "text": edited})
            state, _ = ws.job("Applying changes to Tiny")
            ws.send({"type": "check_updates"})
            ws.apps(lambda a: a.get("tiny", {}).get("update"), 15)
            ws.send({"type": "update", "id": "tiny"})
            error = ws.of("error")
            check("an edited file is not overwritten by the store's",
                  error and "not the store's file as installed" in error["text"] and open(installed).read() == edited, error)
            ws.sock.close()
        # Docker is not up yet when the stores are looked at.
        down = os.path.join(data, "demo", "docker", "down")
        open(down, "w").close()
        with demo_hearthd(hearthd, tmp, env, "Docker is not answering", catalog=True) as (port, _, _):
            _, _, set_cookie = request(port, "POST", "/api/login", {"password": PASSWORD})
            ws = Socket(port, (set_cookie or "").split(";")[0])
            ws.of("hello")
            ws.send({"type": "refresh_sources"})
            ws.job("Downloading app stores")
            ws.of("store")
            time.sleep(0.5)
            os.remove(down)
            flagged = ws.apps(lambda a: a.get("tiny", {}).get("update"), 15)
            said = ws.wait(ready, 1)
            check("an update known before a restart still is, and is not news", flagged is not None and said is None, said)
            ws.sock.close()


TUNED = """# From the store.
name: tuned
services:
  web:
    image: example/tuned:{tag}
    ports:
      - "8480:80"
    environment:
      TOKEN: change-me
      ROOT: /data/$AppID
    volumes:
      - ./data:/data
x-casaos:
  title: Tuned
  version: "{tag}"
  developer: Example
  website: https://tuned.example
  tips:
    before_install: Log in as **admin**.
  port_map: "8480"
"""


def store_settings(hearthd):
    """What a store app's page asks and sends: its details, what can be set
    in its file, the file with changes made, and an install with them that
    keeps them when the store's file changes."""
    with tempfile.TemporaryDirectory() as tmp:
        store_file = os.path.join(tmp, "tuned-store", "Apps", "Tuned", "docker-compose.yml")
        os.makedirs(os.path.dirname(store_file))
        write = lambda tag: open(store_file, "w").write(TUNED.format(tag=tag))
        write(1)
        with demo_hearthd(hearthd, tmp, os.environ.copy(), "Docker API", catalog=True) as (port, data, _):
            _, ws = login(port)
            installed = os.path.join(data, "demo", "stacks", "tuned", "compose.yaml")
            ws.apps(lambda a: "jellyfin" in a)
            ws.send({"type": "add_source", "location": os.path.join(tmp, "tuned-store")})
            ws.of("store")

            ws.send({"type": "offer", "id": "tuned"})
            offer = ws.of("offer") or {}
            setup = offer.get("setup") or {}
            settings = {s["key"]: s for service in setup.get("services", []) for s in service["settings"]}
            check("a store app's page has its details before it is installed",
                  (offer.get("version"), offer.get("developer")) == ("1", "Example")
                  and offer["links"] == [["Website", "https://tuned.example"]]
                  and offer["app"]["name"] == "Tuned" and offer["app"]["tips"] == "Log in as **admin**."
                  and not offer["app"]["installed"], offer)
            check("and every port, folder and variable that can be set",
                  {key: s["value"] for key, s in settings.items()} == {
                      "web/port/80/tcp": "8480", "web/folder//data": "./data",
                      "web/variable/TOKEN": "change-me", "web/variable/ROOT": "/data/tuned"}
                  and settings["web/port/80/tcp"]["web"] and setup["text"] == TUNED.format(tag=1)
                  and setup["path"] == installed and not setup["problem"]
                  and not any(s["problem"] for s in settings.values()), setup)

            def ask(seq, changes, text=TUNED.format(tag=1)):
                ws.send({"type": "setup", "id": "tuned", "seq": seq, "text": text,
                         "changes": [{"key": key, "value": value} for key, value in changes.items()]})
                return ws.of("setup") or {}

            def first(setup, key):
                return next(s for service in setup["services"] for s in service["settings"] if s["key"] == key)

            taken = ask(7, {"web/port/80/tcp": "8096"})
            said = first(taken, "web/port/80/tcp")
            check("a port another app has is said at once, with one that is free",
                  taken["seq"] == 7 and "Jellyfin" in said["problem"] and said["instead"] == "8097", said)
            wrong = ask(8, {"web/port/80/tcp": "http"})
            said = first(wrong, "web/port/80/tcp")
            check("what is not a port is shown as typed and left out of the file",
                  said["value"] == "http" and "port number" in said["problem"] and wrong["text"] == TUNED.format(tag=1), wrong)
            broken = ask(9, {}, "services: [oops")
            check("a file that is not YAML says so and has no settings", broken["problem"] and not broken["services"], broken)
            changes = {"web/port/80/tcp": "8481", "web/variable/TOKEN": "a$b \"c\" # d"}
            tuned = lambda tag: (TUNED.format(tag=tag).replace('"8480:80"', '"8481:80"')
                                 .replace("TOKEN: change-me", 'TOKEN: "a$$b \\"c\\" # d"')
                                 .replace('port_map: "8480"', 'port_map: "8481"'))
            good = ask(10, changes)
            check("a change rewrites its own value and nothing else", good["text"] == tuned(1) and not good["problem"], good["text"])
            check("and asking changes nothing on the server", not os.path.exists(installed))

            sent = [{"key": key, "value": value} for key, value in changes.items()]
            ws.send({"type": "install", "id": "tuned", "compose": TUNED.format(tag=1),
                     "changes": [{"key": "web/port/80/tcp", "value": "http"}]})
            error = ws.of("error")
            check("an install with a change that cannot be made is refused",
                  error and "port number" in error["text"] and not os.path.exists(installed), error)
            ws.send({"type": "install", "id": "tuned", "compose": TUNED.format(tag=1), "changes": sent})
            state, _ = ws.job("Installing Tuned")
            apps = ws.apps(lambda a: a.get("tuned", {}).get("state") == "running")
            check("an install takes the changes with it, and opens on the port chosen",
                  state == "done" and open(installed).read() == tuned(1) and apps and apps["tuned"]["port"] == 8481,
                  open(installed).read())
            ws.send({"type": "offer", "id": "tuned"})
            offer = ws.of("offer") or {}
            check("its page knows it is installed", offer.get("app", {}).get("installed"), offer.get("app"))

            write(2)
            ws.send({"type": "check_updates"})
            flagged = ws.apps(lambda a: a.get("tuned", {}).get("update"), 15)
            ws.send({"type": "update", "id": "tuned"})
            state, _ = ws.job("Updating Tuned")
            check("the store's next file is taken with the same choices made in it",
                  flagged is not None and state == "done" and open(installed).read() == tuned(2), open(installed).read())
            write(3)
            ws.send({"type": "save_compose", "id": "tuned", "text": tuned(2) + "# mine\n"})
            ws.job("Applying changes to Tuned")
            ws.send({"type": "check_updates"})
            ws.apps(lambda a: a.get("tuned", {}).get("update"), 15)
            ws.send({"type": "update", "id": "tuned"})
            error = ws.of("error")
            check("but never over an edit made since",
                  error and "not the store's file as installed" in error["text"]
                  and open(installed).read() == tuned(2) + "# mine\n", error)
            # The port chosen is one the store's next file publishes too.
            ws.send({"type": "save_compose", "id": "tuned", "text": tuned(2)})
            ws.job("Applying changes to Tuned")
            with open(store_file, "w") as handle:
                handle.write(TUNED.format(tag=4).replace('      - "8480:80"\n', '      - "8480:80"\n      - "8481:443"\n'))
            ws.send({"type": "check_updates"})
            ws.apps(lambda a: a.get("tuned", {}).get("update"), 15)
            ws.send({"type": "update", "id": "tuned"})
            error = ws.of("error")
            check("nor when a port would be in the file twice",
                  error and "8481/tcp is in this file twice" in error["text"] and open(installed).read() == tuned(2), error)

            def add(name, text):
                file = os.path.join(tmp, "tuned-store", "Apps", name, "docker-compose.yml")
                os.makedirs(os.path.dirname(file))
                with open(file, "w") as handle:
                    handle.write(text)

            # Docker reads this list; a stricter reader does not.
            outdented = "name: outdented\nservices:\n  web:\n    image: example/outdented:1\n    command: [\n      \"serve\"\n    ]\n    ports:\n      - \"8490:80\"\n"
            add("Outdented", outdented)
            add("Immich", "name: immich\nservices:\n  web:\n    image: example/immich:1\n    ports:\n      - \"8491:80\"\n")
            ws.send({"type": "offer", "id": "outdented"})
            setup = (ws.of("offer") or {}).get("setup") or {}
            check("a file whose settings cannot be changed one by one still shows them",
                  setup.get("problem") == "" and [(s["value"], s["fixed"]) for s in setup["services"][0]["settings"]] == [("8490", True)], setup)
            ws.send({"type": "install", "id": "outdented", "compose": outdented, "changes": []})
            state, _ = ws.job("Installing Outdented")
            check("and installs as it is", state == "done")
            ws.send({"type": "offer", "id": "immich"})
            setup = (ws.of("offer") or {}).get("setup") or {}
            check("an app made elsewhere with the same name is said to be in the way", "called immich" in setup.get("problem", ""), setup)
            ws.send({"type": "install", "id": "immich", "compose": setup.get("text"), "changes": []})
            error = ws.of("error")
            check("and is not replaced", error and "called immich" in error["text"]
                  and not os.path.exists(os.path.join(data, "demo", "stacks", "immich")), error)
            ws.send({"type": "offer", "id": "nosuchapp"})
            none = ws.of("no_offer")
            check("an app in no store has no page", none and none["id"] == "nosuchapp" and "no longer in a store" in none["text"], none)
            ws.sock.close()


def crashes(hearthd):
    """What Activity says of an app that crashes: its alert the first time,
    and always how it is now."""
    with tempfile.TemporaryDirectory() as tmp:
        with demo_hearthd(hearthd, tmp, os.environ.copy(), "open http") as (port, data, _):
            _, ws = login(port)
            state_file = os.path.join(data, "demo", "docker", "state.json")
            ws.apps(lambda a: a.get("immich", {}).get("state") == "running")

            def put(name, running, code=0):
                state = json.load(open(state_file))
                for container in state["containers"]:
                    if container["name"].startswith(name):
                        container.update(running=running, exit_code=code)
                with open(state_file + ".new", "w") as handle:
                    json.dump(state, handle)
                os.replace(state_file + ".new", state_file)

            def said(name):
                """The next event about the app, then any that came along."""
                about = lambda m: m["type"] == "event" and name in m["text"]
                first = ws.wait(about)
                return [m["text"] for m in (first, ws.wait(about, 1)) if m]

            one = "immich-server"
            put(one, False, 1)
            failed = "Immich stopped with an error (exit code 1)."
            events = said("Immich")
            check("a part of an app that crashes is said once", events == [failed], events)
            put(one, True)
            events = said("Immich")
            check("and so is that it runs again", events == ["Resolved: " + failed], events)

            put("jellyfin", False, 1)
            events = said("Jellyfin")
            check("an app that crashes is said once", events == ["Jellyfin stopped with an error (exit code 1)."], events)
            put("jellyfin", True)
            events = said("Jellyfin")
            check("and that it runs again is too", events == ["Jellyfin started"], events)
            put("jellyfin", False, 1)
            events = said("Jellyfin")
            check("one that crashes again within the hour is not lost", events == ["Jellyfin stopped"], events)
            ws.sock.close()


def helper_stand_in(path, answer):
    """A stand-in for hearth-priv on the socket `path`: records each JSON
    request in the returned list and replies with `answer(seen)`, so nothing
    here needs root. Returns the list and the listener."""
    seen = []
    listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    listener.bind(path)
    listener.listen(4)

    def serve():
        while True:
            try:
                conn, _ = listener.accept()
            except OSError:
                return
            data = b""
            while True:
                chunk = conn.recv(4096)
                if not chunk:
                    break
                data += chunk
            seen.append(json.loads(data))
            conn.sendall(json.dumps(answer(seen)).encode() + b"\n")
            conn.close()

    threading.Thread(target=serve, daemon=True).start()
    return seen, listener


def privileged_helper(hearthd):
    """Power goes through hearth-priv's socket. A stand-in records the one
    JSON request and refuses a second."""
    with tempfile.TemporaryDirectory() as tmp:
        path = os.path.join(tmp, "priv.sock")
        seen, listener = helper_stand_in(path, lambda seen: {"ok": True, "done": ["run systemctl reboot"]}
                                         if len(seen) == 1 else {"error": "the stand-in takes one request"})
        port = free_port()
        env = os.environ.copy()
        env["HEARTH_PRIV_SOCKET"] = path
        env["DOCKER_HOST"] = "unix://" + os.path.join(tmp, "no-docker.sock")
        log = open(os.path.join(tmp, "hearthd.log"), "w")
        server = subprocess.Popen([hearthd, "--bind", f"127.0.0.1:{port}", "--web", os.path.join(ROOT, "web"),
                                   "--data", os.path.join(tmp, "data"), "--allow-power"], stderr=log, env=env)
        try:
            _, ws = login(port)
            ws.send({"type": "power", "action": "restart"})
            notice = ws.wait(lambda m: m["type"] in ("notice", "error"))
            check("power asks the helper, and says what happened", notice and notice["type"] == "notice"
                  and seen == [{"op": "power", "action": "reboot"}], (notice, seen))
            ws.send({"type": "power", "action": "shut_down"})
            error = ws.wait(lambda m: m["type"] in ("notice", "error"))
            check("a refusal from the helper is shown", error and error["type"] == "error"
                  and "one request" in error["text"] and seen[1] == {"op": "power", "action": "poweroff"}, (error, seen))
            listener.close()
            os.unlink(path)
            ws.send({"type": "power", "action": "restart"})
            error = ws.wait(lambda m: m["type"] in ("notice", "error"))
            check("a missing helper is named", error and error["type"] == "error" and "hearth-priv.socket" in error["text"], error)
            ws.sock.close()
        finally:
            server.terminate()
            server.wait()
            log.close()


def agent_relay(hearthd):
    """The Agent page's four requests, against scripts/fake-hermes.py: who may
    make them, what is passed on, and that the key stays in hearthd."""
    with tempfile.TemporaryDirectory() as tmp:
        hermes_port, port = free_port(), free_port()
        key = os.path.join(tmp, "agent.key")
        with open(key, "w") as f:
            f.write("relay-secret\n")
        flags = ["--agent-url", f"http://127.0.0.1:{hermes_port}", "--agent-key-file", key]
        half = subprocess.run([hearthd, "--demo", "--bind", f"127.0.0.1:{port}"] + flags[:2],
                              capture_output=True, text=True, timeout=10)
        check("an agent address without a key does not start", half.returncode != 0 and "go together" in half.stderr, half.stderr)
        far = subprocess.run([hearthd, "--demo", "--bind", f"127.0.0.1:{port}", "--agent-url", "http://10.0.0.1:1", "--agent-key-file", key],
                             capture_output=True, text=True, timeout=10)
        check("the key is not sent over plain http to another machine", far.returncode != 0 and "https" in far.stderr, far.stderr)
        answers = open(os.path.join(tmp, "answers"), "w+")
        hermes = subprocess.Popen([sys.executable, os.path.join(ROOT, "scripts", "fake-hermes.py"), str(hermes_port), "relay-secret"], stdout=answers)
        server = subprocess.Popen([hearthd, "--demo", "--bind", f"127.0.0.1:{port}", "--web", os.path.join(ROOT, "web"),
                                   "--data", os.path.join(tmp, "data")] + flags, stderr=subprocess.DEVNULL)
        try:
            listening(port)
            listening(hermes_port)
            session = "hearth-" + "a" * 32
            message = {"text": "restart jellyfin", "session": session}
            status, _, _ = request(port, "POST", "/api/agent/runs", message)
            check("the agent needs a login", status == 401, status)
            _, _, cookie = request(port, "POST", "/api/setup", {"password": PASSWORD})
            cookie = cookie.split(";")[0]
            status, _, _ = request(port, "POST", "/api/agent/runs", message, cookie=cookie, headers={"Origin": "http://evil.example"})
            check("another site cannot talk to the agent", status == 403, status)
            status, _, _ = request(port, "POST", "/api/agent/runs", dict(message, session="../default"), cookie=cookie)
            check("a made-up conversation is refused", status == 400, status)
            status, body, _ = request(port, "POST", "/api/agent/runs", message, cookie=cookie)
            run = body["run"]
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
            conn.request("GET", f"/api/agent/runs/{run}/events", headers={"Cookie": cookie})
            stream = conn.getresponse()
            seen, question = [], None
            while not question:
                line = stream.readline().decode()
                if line.startswith("data:"):
                    seen.append(json.loads(line[5:]))
                    question = seen[-1] if seen[-1]["event"] == "approval.request" else None
            check("events arrive as they happen", stream.getheader("Content-Type") == "text/event-stream", seen)
            path, good = f"/api/agent/runs/{run}/approval", {"request": question["prompt_id"], "generation": 7}
            status, _, _ = request(port, "POST", path, dict(good, choice="always"), cookie=cookie)
            check("a standing yes is refused", status in (400, 422), status)
            status, _, _ = request(port, "POST", path, dict(good, choice="once", request="another"), cookie=cookie)
            check("an answer to another question is refused", status == 409, status)
            status, _, _ = request(port, "POST", path, dict(good, choice="once"))
            check("an answer needs a login", status == 401, status)
            status, _, _ = request(port, "POST", path, dict(good, choice="once"), cookie=cookie)
            rest = stream.read().decode()
            answers.seek(0)
            check("a yes reaches the agent once", status == 200 and answers.read() == "answer once\n" and "is back" in rest, rest)
            check("the key never reaches the browser", "relay-secret" not in rest + json.dumps(seen))
            for bad in ("run_1", "..%2f..%2fhealth", "run_" + "A" * 32):
                status, _, _ = request(port, "POST", f"/api/agent/runs/{bad}/stop", {}, cookie=cookie)
                check(f"a run called {bad[:8]} is not asked for", status == 404, status)
            hermes.terminate()
            hermes.wait()
            status, body, _ = request(port, "POST", "/api/agent/runs", message, cookie=cookie)
            check("Hermes being down is said plainly", status == 502 and "not answering" in body["error"], (status, body))
        finally:
            server.terminate()
            server.wait()
            hermes.kill()
            answers.close()


def app_names(hearthd):
    """With --app-domain, hearthd asks the helper for one name per app with
    a port: once at start, again when an app is installed or removed, and
    never for a list the helper already took or refused."""
    with tempfile.TemporaryDirectory() as tmp:
        path = os.path.join(tmp, "priv.sock")
        refuse = threading.Event()
        seen, listener = helper_stand_in(path, lambda seen: {"error": "nginx refused the app names (stand-in)"}
                                         if refuse.is_set() else {"ok": True, "done": ["write hearth-apps.conf"]})
        env = os.environ.copy()
        env["HEARTH_PRIV_SOCKET"] = path
        port = free_port()
        data = os.path.join(tmp, "data")
        log = open(os.path.join(tmp, "hearthd.log"), "w")
        server = subprocess.Popen([hearthd, "--demo", "--bind", f"127.0.0.1:{port}", "--web", os.path.join(ROOT, "web"),
                                   "--catalog", os.path.join(ROOT, "catalog"), "--data", data,
                                   "--app-domain", "box.test"], stderr=log, env=env)

        def asked(count, timeout=10.0):
            """Waits for the helper's `count`th request."""
            deadline = time.time() + timeout
            while time.time() < deadline and len(seen) < count:
                time.sleep(0.1)
            return seen[count - 1] if len(seen) >= count else None

        def names(request):
            return {s["name"]: s["port"] for s in request["sites"]} if request else {}

        try:
            _, ws = login(port)
            first = asked(1)
            hello = Socket(port, ws.cookie).of("hello")
            check("the page is told the app domain", hello and hello["app_domain"] == "box.test", hello and hello.get("app_domain"))
            check("at start the helper is asked for a name per app with a port",
                  first and first["op"] == "app_sites" and names(first).get("jellyfin") == 8096
                  and set(first) == {"op", "sites"} and [s["name"] for s in first["sites"]] == sorted(names(first))
                  and all(set(s) == {"name", "port", "https"} for s in first["sites"]), names(first))
            time.sleep(7)
            check("an unchanged app list asks nothing more", len(seen) == 1, seen[1:])
            ws.send({"type": "set_app", "id": "jellyfin", "running": False})
            ws.apps(lambda a: a.get("jellyfin", {}).get("state") == "stopped", 15)
            time.sleep(4)
            check("stopping an app keeps its name", len(seen) == 1, seen[1:])
            ws.send({"type": "set_app", "id": "jellyfin", "running": True})
            ws.apps(lambda a: a.get("jellyfin", {}).get("state") == "running", 15)

            web_port = free_port("0.0.0.0")
            compose = f"name: hermes\nservices:\n  web:\n    image: example/hermes:1\n    ports:\n      - \"{web_port}:80\"\n"
            ws.send({"type": "install_custom", "name": "", "text": compose})
            state, _ = ws.job("Installing")
            added = asked(2, 15)
            check("installing an app asks for its name", state == "done" and names(added).get("hermes") == web_port
                  and names(added).items() >= names(first).items(), (state, names(added)))
            ws.send({"type": "remove", "id": "hermes", "delete_data": True})
            state, _ = ws.job("Removing")
            removed = asked(3, 15)
            check("removing it asks without it", state == "done" and names(removed) == names(first), (state, names(removed)))

            refuse.set()
            ws.send({"type": "install_custom", "name": "", "text": compose})
            ws.job("Installing")
            event = ws.wait(lambda m: m["type"] == "event" and "app names could not be set up" in m["text"], 15)
            check("a refusal is one event that names the reason", event and "stand-in" in event["text"], event)
            time.sleep(7)
            later = Socket(port, ws.cookie).of("hello")
            refusals = [e for e in later["events"] if "could not be set up" in e["text"]] if later else []
            check("a refused list is not asked again", len(seen) == 4 and len(refusals) == 1, (len(seen), len(refusals)))
            refuse.clear()
            other_port = free_port("0.0.0.0")
            ws.send({"type": "install_custom", "name": "", "text": compose.replace("hermes", "iris").replace(str(web_port), str(other_port))})
            ws.job("Installing")
            again = asked(5, 15)
            check("a changed list is asked again after a refusal",
                  names(again).get("hermes") == web_port and names(again).get("iris") == other_port, names(again))
            ws.sock.close()
        finally:
            listener.close()
            server.terminate()
            server.wait()
            log.close()


LSBLK = {"blockdevices": [
    {"name": "/dev/sda", "type": "disk", "size": 512110190592, "fstype": None, "label": None, "model": "System SSD",
     "tran": "sata", "mountpoints": [None], "children": [
        {"name": "/dev/sda1", "type": "part", "size": 512110190592, "fstype": "ext4", "label": None, "model": None,
         "tran": None, "mountpoints": ["/"]}]},
    {"name": "/dev/sdb", "type": "disk", "size": 32010928128, "fstype": None, "label": None, "model": "Ultra Fit",
     "tran": "usb", "mountpoints": [None], "children": [
        {"name": "/dev/sdb1", "type": "part", "size": 32009879552, "fstype": "exfat", "label": "PHOTOS", "model": None,
         "tran": None, "mountpoints": [None]},
        {"name": "/dev/sdb2", "type": "part", "size": 1048576, "fstype": None, "parttype": "0x83", "label": None, "model": None,
         "tran": None, "mountpoints": [None]}]},
    {"name": "/dev/sdc", "type": "disk", "size": 4000787030016, "fstype": "ext4", "label": "old", "model": "WDC",
     "tran": "sata", "mountpoints": ["/mnt/hearth/old"]},
]}
FINDMNT = {"filesystems": [
    {"target": "/", "source": "/dev/sda1", "fstype": "ext4"},
    {"target": "/mnt/hearth/old", "source": "/dev/sdc", "fstype": "ext4"},
]}


def disks(hearthd):
    """The storage page with --allow-mount. lsblk and findmnt are shims that
    print a recorded list, and the helper is a stand-in, so no disk of the
    machine running this is read or touched."""
    with tempfile.TemporaryDirectory() as tmp:
        shims = os.path.join(tmp, "bin")
        os.makedirs(shims)
        for name, listing in (("lsblk", LSBLK), ("findmnt", FINDMNT)):
            with open(os.path.join(shims, name), "w") as f:
                f.write("#!/bin/sh\ncat <<'EOF'\n" + json.dumps(listing) + "\nEOF\n")
            os.chmod(os.path.join(shims, name), 0o755)
        path = os.path.join(tmp, "priv.sock")
        seen, listener = helper_stand_in(path, lambda seen: {"ok": True, "done": [seen[-1]["op"]]})
        port = free_port()
        env = os.environ.copy()
        env["PATH"] = shims + os.pathsep + env.get("PATH", "")
        env["HEARTH_PRIV_SOCKET"] = path
        env["HEARTH_CONFIRM_SECS"] = "2"
        data = os.path.join(tmp, "data")
        log = open(os.path.join(tmp, "hearthd.log"), "w")
        server = subprocess.Popen([hearthd, "--demo", "--bind", f"127.0.0.1:{port}", "--web", os.path.join(ROOT, "web"),
                                   "--catalog", os.path.join(ROOT, "catalog"), "--data", data, "--allow-mount"],
                                  stderr=log, env=env)
        try:
            _, ws = login(port)
            # Samba accounts follow the first password when smbd is here.
            del seen[:]
            ws.send({"type": "storage"})
            storage = ws.of("storage")
            devices = {d["path"]: d for d in storage["devices"]} if storage else {}
            stick = devices.get("/dev/sdb1", {})
            check("a USB disk is listed, free to mount", stick.get("usb") and stick.get("mountable")
                  and stick.get("label") == "PHOTOS" and stick.get("parent") == "/dev/sdb", stick)
            check("the system disk is listed but not mountable", "/dev/sda1" in devices
                  and not devices["/dev/sda1"]["mountable"] and not devices["/dev/sda1"]["mounts"][0]["hearth"])

            ws.send({"type": "mount", "device": "/dev/sdb1", "target": "/mnt/hearth/PHOTOS"})
            staged = ws.wait(lambda m: m["type"] in ("storage", "error") and (m["type"] == "error" or m["change"]))
            check("mounting asks the helper and waits for Keep", staged and staged["type"] == "storage"
                  and seen[-1] == {"op": "mount", "source": "/dev/sdb1", "target": "/mnt/hearth/PHOTOS", "fstype": "exfat"}
                  and "PHOTOS" in staged["change"]["text"], (staged, seen))
            tab = Socket(port, ws.cookie)
            waits = tab.of("storage", 5)
            check("a browser that opens meanwhile is told of it", waits and waits["change"]
                  and "PHOTOS" in waits["change"]["text"], waits)
            tab.sock.close()
            ws.send({"type": "unmount", "target": "/mnt/hearth/old"})
            error = ws.of("error")
            check("a second change waits for the first", error and "Keep or undo" in error["text"], error)
            ws.send({"type": "keep_storage", "keep": True})
            kept = ws.wait(lambda m: m["type"] == "storage" and m["change"] is None)
            check("keeping ends the wait", kept is not None and len(seen) == 1)
            tab = Socket(port, ws.cookie)
            check("and nobody is told any more", tab.of("storage", 1) is None)
            tab.sock.close()

            ws.send({"type": "unmount", "target": "/"})
            error = ws.of("error")
            check("unmounting / is refused before the helper", error and "never unmounts" in error["text"]
                  and len(seen) == 1, error)
            ws.apps(lambda apps: any(a["state"] != "stopped" for a in apps.values()), 15)
            data_root = os.path.join(data, "demo", "DATA")
            ws.send({"type": "unmount", "target": data_root})
            error = ws.of("error")
            check("the data root is not unmounted while apps run", error and "Stop the apps" in error["text"]
                  and len(seen) == 1, error)
            ws.send({"type": "set_pool", "members": ["/mnt/hearth/old", "/mnt/hearth/PHOTOS"]})
            error = ws.of("error")
            check("the pool is not changed while apps run", error and "Stop your apps" in error["text"]
                  and len(seen) == 1, error)

            ws.send({"type": "unmount", "target": "/mnt/hearth/old"})
            ws.wait(lambda m: m["type"] == "storage" and m["change"])
            undone = ws.wait(lambda m: m["type"] == "event" and "not kept" in m["text"], 8)
            check("an unmount not kept is mounted again", undone is not None and seen[1:] == [
                {"op": "umount", "target": "/mnt/hearth/old"},
                {"op": "mount", "source": "/dev/sdc", "target": "/mnt/hearth/old", "fstype": "ext4"}], seen)

            ws.send({"type": "set_usb_automount", "on": True})
            ws.wait(lambda m: m["type"] == "event" and "USB auto-mount is on" in m["text"])
            check("USB auto-mount goes through the helper", seen[-1] == {"op": "usb_automount", "enable": True}, seen)

            asked = len(seen)
            ws.send({"type": "format", "device": "/dev/sdb2", "confirm": "/dev/sdb", "target": ""})
            error = ws.of("error")
            check("a format with the wrong device typed changes nothing", error and "Nothing was changed" in error["text"]
                  and len(seen) == asked, error)
            ws.send({"type": "format", "device": "/dev/sdb1", "confirm": "/dev/sdb1", "target": ""})
            error = ws.of("error")
            check("a partition holding a file system is not formatted", error and "not an empty data partition" in error["text"]
                  and len(seen) == asked, error)
            ws.send({"type": "format", "device": "/dev/sdb2", "confirm": "/dev/sdb2", "target": "/etc/new"})
            error = ws.of("error")
            check("a bad folder to mount at is refused before the format", error and "Nothing was changed" in error["text"]
                  and len(seen) == asked, error)
            ws.send({"type": "format", "device": "/dev/sdb2", "confirm": "/dev/sdb2", "target": ""})
            state, _ = ws.job("Formatting /dev/sdb2")
            check("an empty partition is formatted through the helper, as a job", state == "done"
                  and seen[asked:] == [{"op": "mkfs_ext4", "device": "/dev/sdb2", "confirm": "/dev/sdb2"}], (state, seen[asked:]))
            ws.sock.close()
        finally:
            listener.close()
            server.terminate()
            server.wait()
            log.close()


def unit_name(path):
    """systemd-escape --path, for the plain paths a test makes."""
    out = ""
    for i, ch in enumerate(path.strip("/")):
        if ch == "/":
            out += "-"
        elif ch.isalnum() or ch in ":_" or (ch == "." and i):
            out += ch
        else:
            out += "\\x%02x" % ord(ch)
    return out + ".mount"


def pool(hearthd):
    """A mergerfs pool at the data root, with no engine and so no running
    apps. The helper's unit for the current pool is read from a test unit
    folder; the helper itself is a stand-in."""
    with tempfile.TemporaryDirectory() as tmp:
        tmp = os.path.realpath(tmp)
        root, stacks, units = (os.path.join(tmp, d) for d in ("DATA", "stacks", "units"))
        disks = {d: os.path.join(tmp, "disks", d) for d in "abc"}
        for d in [root, units, os.path.join(stacks, "tiny"), *disks.values()]:
            os.makedirs(d)
        os.makedirs(os.path.join(disks["b"], "AppData", "tiny"))
        with open(os.path.join(stacks, "tiny", "docker-compose.yml"), "w") as f:
            f.write(f"name: tiny\nservices:\n  web:\n    image: nginx\n    volumes:\n      - {root}/AppData/tiny:/data\n")
        with open(os.path.join(units, unit_name(root)), "w") as f:
            f.write("# Written by hearth-priv. Changes are replaced.\n[Mount]\n"
                    f"What={disks['a']}:{disks['b']}\nWhere={root}\nType=fuse.mergerfs\n")
        shims = os.path.join(tmp, "bin")
        os.makedirs(shims)
        for name, listing in (("lsblk", LSBLK), ("findmnt", FINDMNT)):
            with open(os.path.join(shims, name), "w") as f:
                f.write("#!/bin/sh\ncat <<'EOF'\n" + json.dumps(listing) + "\nEOF\n")
            os.chmod(os.path.join(shims, name), 0o755)
        path = os.path.join(tmp, "priv.sock")
        def answer(seen):
            text = json.dumps(seen[-1])
            if "refused" in text:
                return {"error": "the stand-in refuses", "done": []}
            if "halfway" in text:
                return {"error": "the stand-in stopped halfway", "done": ["run systemctl daemon-reload"]}
            return {"ok": True, "done": ["write pool units"]}

        seen, listener = helper_stand_in(path, answer)
        port = free_port()
        env = os.environ.copy()
        env.update(PATH=shims + os.pathsep + env.get("PATH", ""), HEARTH_PRIV_SOCKET=path,
                   HEARTH_CONFIRM_SECS="2", HEARTH_UNIT_DIR=units,
                   DOCKER_HOST="unix://" + os.path.join(tmp, "no-docker.sock"))
        log = open(os.path.join(tmp, "hearthd.log"), "w")
        server = subprocess.Popen([hearthd, "--bind", f"127.0.0.1:{port}", "--web", os.path.join(ROOT, "web"),
                                   "--data", os.path.join(tmp, "data"), "--data-root", root, "--stacks", stacks,
                                   "--allow-mount"], stderr=log, env=env)
        try:
            _, ws = login(port)
            # Samba accounts follow the first password when smbd is here.
            del seen[:]
            ws.send({"type": "storage"})
            storage = ws.of("storage")
            check("the pool's members are read from its unit", storage and storage["pool"] == [disks["a"], disks["b"]]
                  and storage["data_root"] == root, storage and storage["pool"])
            ws.send({"type": "set_pool", "members": [disks["a"], disks["c"]]})
            error = ws.of("error")
            check("a disk an app keeps files on stays in the pool", error and "tiny" in error["text"]
                  and disks["b"] in error["text"] and not seen, error)
            ws.send({"type": "set_pool", "members": [disks["a"]]})
            error = ws.of("error")
            check("a pool of one disk is refused", error and "at least two" in error["text"], error)
            current = {"op": "write_mount", "pools": [{"mount_point": root, "members": [disks["a"], disks["b"]]}]}
            ws.send({"type": "set_pool", "members": [disks["a"], disks["b"], "/refused"]})
            error = ws.of("error")
            check("a refused pool change is not undone, since nothing changed",
                  error and "refuses" in error["text"] and len(seen) == 1, (error, seen))
            ws.send({"type": "set_pool", "members": [disks["a"], disks["b"], "/halfway"]})
            error = ws.of("error")
            check("a pool change that failed halfway goes back to the pool before",
                  error and "halfway" in error["text"] and len(seen) == 3 and seen[2] == current, (error, seen))
            del seen[:]
            ws.send({"type": "set_pool", "members": [disks["a"], disks["b"], disks["c"]]})
            staged = ws.wait(lambda m: m["type"] in ("storage", "error") and (m["type"] == "error" or m["change"]))
            check("growing the pool asks the helper and waits for Keep", staged and staged["type"] == "storage"
                  and seen == [{"op": "write_mount", "pools": [
                      {"mount_point": root, "members": [disks["a"], disks["b"], disks["c"]]}]}], (staged, seen))
            undone = ws.wait(lambda m: m["type"] == "event" and "not kept" in m["text"], 8)
            check("a pool not kept goes back to its members", undone is not None and seen[1:] == [
                {"op": "write_mount", "pools": [{"mount_point": root, "members": [disks["a"], disks["b"]]}]}], seen)
            ws.sock.close()
        finally:
            listener.close()
            server.terminate()
            server.wait()
            log.close()


def shares(hearthd):
    """Samba shares and remote shares. smbd and mount.cifs are shims that
    only exist, people come from a test /etc, and the helper is a stand-in
    that fails smbpasswd for one password and a mount for one server, so
    nothing here touches Samba or the network."""
    with tempfile.TemporaryDirectory() as tmp:
        tmp = os.path.realpath(tmp)
        root, etc, data = (os.path.join(tmp, d) for d in ("DATA", "etc", "data"))
        for d in [os.path.join(root, "Media"), os.path.join(root, "Drop"), os.path.join(root, "Old"), etc]:
            os.makedirs(d)
        with open(os.path.join(etc, "group"), "w") as f:
            f.write("hearth-share:x:1001:alice,root\n")
        with open(os.path.join(etc, "passwd"), "w") as f:
            f.write("root:x:0:0::/root:/bin/sh\nalice:x:1000:1000::/home/alice:/bin/sh\n")
        casa = os.path.join(etc, "smb.casa.conf")
        with open(casa, "w") as f:
            f.write(f"[Old]\n   comment = CasaOS share Old\n   path = {root}/Old\n   guest ok = yes\n[Away]\npath = /srv/away\n")
        shims = os.path.join(tmp, "bin")
        os.makedirs(shims)
        for name, text in (("lsblk", json.dumps(LSBLK)), ("findmnt", json.dumps(FINDMNT)), ("smbd", ""), ("mount.cifs", "")):
            with open(os.path.join(shims, name), "w") as f:
                f.write("#!/bin/sh\ncat <<'EOF'\n" + text + "\nEOF\n")
            os.chmod(os.path.join(shims, name), 0o755)
        path = os.path.join(tmp, "priv.sock")

        def answer(seen):
            text = json.dumps(seen[-1])
            if "wrong-password" in text:
                return {"error": "smbpasswd failed: exit status 1", "done": []}
            if "refusing-nas" in text:
                return {"error": "mount failed: Permission denied", "done": ["create the folder"]}
            return {"ok": True, "done": [seen[-1]["op"]]}

        seen, listener = helper_stand_in(path, answer)
        port = free_port()
        env = os.environ.copy()
        env.update(PATH=shims + os.pathsep + env.get("PATH", ""), HEARTH_PRIV_SOCKET=path,
                   HEARTH_CONFIRM_SECS="2", HEARTH_ETC=etc, HEARTH_CASA_SMB=casa,
                   DOCKER_HOST="unix://" + os.path.join(tmp, "no-docker.sock"))
        log = open(os.path.join(tmp, "hearthd.log"), "w")
        server = subprocess.Popen([hearthd, "--bind", f"127.0.0.1:{port}", "--web", os.path.join(ROOT, "web"),
                                   "--data", data, "--data-root", root, "--stacks", os.path.join(tmp, "stacks"),
                                   "--allow-mount"], stderr=log, env=env)
        try:
            _, ws = login(port)
            # Samba accounts follow the first password when smbd is here.
            del seen[:]
            ws.send({"type": "storage"})
            storage = ws.of("storage")
            found = storage["shares"] if storage else {}
            check("shares list Samba, the hearth-share people and CasaOS's shares",
                  found.get("samba") and found.get("cifs") and found.get("people") == [{"name": "alice", "samba": False}]
                  and found.get("casaos") == [f"{root}/Old"], found)

            media = {"name": "Media", "path": f"{root}/Media", "read_only": False, "guest": False, "users": ["alice"]}
            ws.send({"type": "save_share", "previous": "", "share": media, "passwords": []})
            error = ws.of("error")
            check("a person without a Samba password needs one typed", error and "Type a Samba password for alice"
                  in error["text"] and not seen, error)
            ws.send({"type": "save_share", "previous": "", "share": media,
                     "passwords": [{"user": "alice", "password": "wrong-password"}]})
            error = ws.of("error")
            ws.send({"type": "storage"})
            storage = ws.of("storage")
            check("a failed smbpasswd leaves the share unsaved", error and "not saved" in error["text"]
                  and [r["op"] for r in seen] == ["smbpasswd"] and storage["shares"]["shares"] == []
                  and storage["change"] is None, (error, seen))
            del seen[:]
            ws.send({"type": "save_share", "previous": "", "share": media,
                     "passwords": [{"user": "alice", "password": "correct horse"}]})
            staged = ws.wait(lambda m: m["type"] in ("storage", "error") and (m["type"] == "error" or m["change"]))
            served = {"name": "Media", "path": f"{root}/Media", "users": ["alice"], "read_only": False, "guest": False}
            check("saving sets the password, writes Samba's file and reloads, then waits for Keep",
                  staged and staged["type"] == "storage" and seen == [
                      {"op": "smbpasswd", "username": "alice", "password": "correct horse"},
                      {"op": "samba_conf", "shares": [served], "mac": False},
                      {"op": "smbcontrol"}]
                  and staged["shares"]["shares"] == [media] and staged["shares"]["people"][0]["samba"], (staged, seen))
            ws.send({"type": "keep_storage", "keep": True})
            ws.wait(lambda m: m["type"] == "storage" and m["change"] is None)

            del seen[:]
            drop = {"name": "Drop", "path": f"{root}/Drop", "read_only": True, "guest": True, "users": []}
            ws.send({"type": "save_share", "previous": "", "share": drop, "passwords": []})
            ws.wait(lambda m: m["type"] == "storage" and m["change"])
            undone = ws.wait(lambda m: m["type"] == "event" and "not kept" in m["text"], 8)
            ws.send({"type": "storage"})
            storage = ws.of("storage")
            check("a share not kept goes back, in Samba and in the list", undone is not None
                  and [r["op"] for r in seen] == ["samba_conf", "smbcontrol", "samba_conf", "smbcontrol"]
                  and seen[2]["shares"] == [served] and storage["shares"]["shares"] == [media], (seen, storage))

            del seen[:]
            ws.send({"type": "import_casa_shares"})
            event = ws.wait(lambda m: m["type"] == "event" and "CasaOS" in m["text"])
            storage = ws.wait(lambda m: m["type"] == "storage" and len(m["shares"]["shares"]) == 2)
            check("CasaOS's shares come in naming nobody, and Samba is not touched", event and not seen
                  and storage["shares"]["shares"][-1] == {"name": "Old", "path": f"{root}/Old", "read_only": False,
                                                          "guest": False, "users": []}
                  and "/srv/away" in event["text"] and storage["shares"]["casaos"] == [], (event, storage))

            target = f"/mnt/hearth/hearth-check-{os.getpid()}"
            ws.send({"type": "add_remote", "source": "//refusing-nas/films", "target": target,
                     "username": "alex", "password": "s3cret pass"})
            error = ws.of("error")
            cifs_dir = os.path.join(data, "cifs")
            check("a share that does not connect is not remembered, nor its login", error and "not connected" in error["text"]
                  and not (os.path.isdir(cifs_dir) and os.listdir(cifs_dir)), error)
            del seen[:]
            ws.send({"type": "add_remote", "source": "//nas/films", "target": target,
                     "username": "alex", "password": "s3cret pass"})
            staged = ws.wait(lambda m: m["type"] in ("storage", "error") and (m["type"] == "error" or m["change"]))
            files = os.listdir(cifs_dir) if os.path.isdir(cifs_dir) else []
            login_file = os.path.join(cifs_dir, files[0]) if files else ""
            mode = os.stat(login_file).st_mode & 0o777 if login_file else None
            check("a remote share mounts with its login, which is kept in a 0600 file", staged and staged["type"] == "storage"
                  and seen and seen[0]["op"] == "mount" and seen[0]["fstype"] == "cifs" and seen[0]["username"] == "alex"
                  and seen[0]["password"] == "s3cret pass" and (os.geteuid() == 0 or len(seen[0].get("owner", [])) == 2) and mode == 0o600,
                  (staged, seen, files, mode))
            database = b"".join(open(os.path.join(data, name), "rb").read() for name in ("hearth.db", "hearth.db-wal")
                                if os.path.exists(os.path.join(data, name)))
            check("the login is not in the database", database and b"s3cret" not in database
                  and login_file.encode() in database, login_file)
            remote = (staged or {}).get("shares", {}).get("remotes", [{}])[0]
            check("the remote share is listed with its user", remote.get("source") == "//nas/films"
                  and remote.get("username") == "alex" and remote.get("target") == target, remote)
            ws.send({"type": "keep_storage", "keep": True})
            ws.wait(lambda m: m["type"] == "storage" and m["change"] is None)
            ws.send({"type": "remove_remote", "target": target})
            ws.wait(lambda m: m["type"] == "event" and "forgotten" in m["text"])
            check("forgetting a share deletes its login", not os.path.exists(login_file))
            ws.sock.close()
        finally:
            listener.close()
            server.terminate()
            server.wait()
            log.close()


def accounts(hearthd):
    """Several people log in, each an admin. With --allow-mount and Samba
    (a shim here), each one's Samba account follows their password through
    the helper, a stand-in that refuses one password."""
    with tempfile.TemporaryDirectory() as tmp:
        etc, shims = os.path.join(tmp, "etc"), os.path.join(tmp, "bin")
        os.makedirs(etc)
        os.makedirs(shims)
        with open(os.path.join(etc, "group"), "w") as f:
            f.write("hearth-share:x:1001:admin,bob\n")
        with open(os.path.join(etc, "passwd"), "w") as f:
            f.write("admin:x:1000:1000:Hearth account:/nonexistent:/usr/sbin/nologin\n"
                    "bob:x:1001:1001:Hearth account:/nonexistent:/usr/sbin/nologin\n")
        with open(os.path.join(shims, "smbd"), "w") as f:
            f.write("#!/bin/sh\n")
        os.chmod(os.path.join(shims, "smbd"), 0o755)
        path = os.path.join(tmp, "priv.sock")

        def answer(seen):
            if seen[-1].get("password") == "samba-says-no":
                return {"error": "smbpasswd failed: exit status 1", "done": []}
            return {"ok": True, "done": [seen[-1]["op"]]}

        seen, listener = helper_stand_in(path, answer)
        port = free_port()
        env = os.environ.copy()
        env.update(PATH=shims + os.pathsep + env.get("PATH", ""), HEARTH_PRIV_SOCKET=path, HEARTH_ETC=etc,
                   DOCKER_HOST="unix://" + os.path.join(tmp, "no-docker.sock"))
        log = open(os.path.join(tmp, "hearthd.log"), "w")
        server = subprocess.Popen([hearthd, "--bind", f"127.0.0.1:{port}", "--web", os.path.join(ROOT, "web"),
                                   "--data", os.path.join(tmp, "data"), "--allow-mount"], stderr=log, env=env)
        try:
            status, ws = login(port)
            check("the first password becomes the first person, with a Samba account", status == 200 and seen == [
                {"op": "add_person", "username": "admin"},
                {"op": "smbpasswd", "username": "admin", "password": PASSWORD}], seen)
            ws.send({"type": "accounts"})
            listed = ws.of("accounts")
            check("the people are listed", listed and listed["names"] == ["admin"] and listed["samba"], listed)

            del seen[:]
            ws.send({"type": "add_account", "name": "bob", "password": "bob's password"})
            listed = ws.wait(lambda m: m["type"] in ("accounts", "error"))
            check("adding a person makes their Samba account, password on stdin", listed
                  and listed.get("names") == ["admin", "bob"] and seen == [
                      {"op": "add_person", "username": "bob"},
                      {"op": "smbpasswd", "username": "bob", "password": "bob's password"}], (listed, seen))
            status, _, bob_cookie = request(port, "POST", "/api/login", {"name": "bob", "password": "bob's password"})
            check("a second person logs in by name", status == 200 and bob_cookie)
            status, reply, _ = request(port, "POST", "/api/login", {"password": PASSWORD})
            check("with two people, a password alone is not enough", status == 401
                  and "name" in reply.get("error", ""), (status, reply))

            ws.send({"type": "add_account", "name": "carol", "password": "samba-says-no"})
            error = ws.of("error")
            ws.send({"type": "accounts"})
            listed = ws.of("accounts")
            check("a person Samba refuses is not added", error and "not added" in error["text"]
                  and listed["names"] == ["admin", "bob"], (error, listed))
            status, admin_cookie_reply, admin_cookie = request(port, "POST", "/api/login", {"name": "admin", "password": PASSWORD})
            admin = (admin_cookie or "").split(";")[0]
            status, reply, _ = request(port, "POST", "/api/password",
                                       {"current": PASSWORD, "new": "samba-says-no"}, cookie=admin)
            again, _, _ = request(port, "POST", "/api/login", {"name": "admin", "password": PASSWORD})
            check("a password Samba refuses leaves the old one in place", status == 502
                  and "Neither" in reply.get("error", "") and again == 200, (status, reply, again))

            bob = Socket(port, (bob_cookie or "").split(";")[0])
            bob.of("hello")
            del seen[:]
            ws.send({"type": "remove_account", "name": "bob"})
            listed = ws.wait(lambda m: m["type"] in ("accounts", "error"))
            check("removing a person takes their Samba account away", listed and listed.get("names") == ["admin"]
                  and seen == [{"op": "remove_person", "username": "bob"}], (listed, seen))
            # A quiet page is cut off too: it never hears of its own removal.
            try:
                heard = bob.wait(lambda m: m["type"] == "event" and "no longer" in m["text"], 2)
            except Exception:
                heard = None
            check("a removed person's open page hears nothing more", heard is None, heard)
            bob.send({"type": "accounts"})
            try:
                answered = bob.of("accounts", 3)
            except Exception:
                answered = None
            check("a removed person's open page loses its connection", answered is None, answered)
            ws.send({"type": "remove_account", "name": "admin"})
            error = ws.of("error")
            check("the last person cannot be removed", error and "last person" in error["text"], error)

            for _ in range(5):
                request(port, "POST", "/api/login", {"name": "admin", "password": "wrong password"})
            status, reply, _ = request(port, "POST", "/api/login", {"name": "admin", "password": PASSWORD})
            check("wrong passwords lock logins for a while", status == 429, (status, reply))
            ws.sock.close()
        finally:
            listener.close()
            server.terminate()
            server.wait()
            log.close()


def self_update(hearthd):
    """Hearth's own update, against a fake GitHub releases API on this
    machine: a pre-release is ignored, a tarball whose checksum does not
    match is thrown away, a matching one is kept, and installing it is
    refused because systemd did not start this hearthd."""
    import hashlib
    import http.server
    out = subprocess.run([hearthd, "--version"], capture_output=True, text=True).stdout.strip()
    check("hearthd --version names the version", out.startswith("hearthd ") and out.split()[1][0].isdigit(), out)
    arch = {"x86_64": "amd64", "aarch64": "arm64"}.get(platform.machine())
    if not arch:
        print(f"skip  self-update: Hearth publishes no release for {platform.machine()}")
        return
    asset = f"hearth-linux-{arch}.tar.gz"
    tarball = b"a release tarball"
    state = {"checksum": "0" * 64, "asked": []}

    class Releases(http.server.BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            state["asked"].append(self.path)
            base = f"http://127.0.0.1:{self.server.server_port}"
            def release(tag, prerelease):
                return {"tag_name": tag, "draft": False, "prerelease": prerelease, "assets": [
                    {"name": asset, "browser_download_url": f"{base}/{tag}/{asset}"},
                    {"name": asset + ".sha256", "browser_download_url": f"{base}/{tag}/{asset}.sha256"}]}
            if self.path == "/releases":
                body = json.dumps([release("v99.0.0", True), release("v98.0.0", False)]).encode()
            elif self.path == f"/v98.0.0/{asset}":
                body = tarball
            elif self.path == f"/v98.0.0/{asset}.sha256":
                body = f"{state['checksum']}  {asset}\n".encode()
            else:
                self.send_response(404)
                self.end_headers()
                return
            self.send_response(200)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    releases = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Releases)
    threading.Thread(target=releases.serve_forever, daemon=True).start()
    with tempfile.TemporaryDirectory() as tmp:
        port = free_port()
        env = os.environ.copy()
        env["HEARTH_RELEASES_URL"] = f"http://127.0.0.1:{releases.server_port}/releases"
        env.pop("INVOCATION_ID", None)
        log = open(os.path.join(tmp, "hearthd.log"), "w")
        server = subprocess.Popen([hearthd, "--demo", "--bind", f"127.0.0.1:{port}", "--web", os.path.join(ROOT, "web"),
                                   "--data", os.path.join(tmp, "data")], stderr=log, env=env)
        staged = os.path.join(tmp, "data", "update", "hearth.tar.gz")
        try:
            status, ws = login(port)
            ws.send({"type": "hearth_release"})
            known = ws.of("hearth_release")
            check("Settings knows this version and that nothing is ready", known and known["current"] and not known["ready"]
                  and not known["can_apply"], known)
            ws.send({"type": "check_hearth"})
            bad = ws.of("hearth_release", 15)
            check("a release whose checksum does not match is thrown away", bad and bad["latest"] == "98.0.0"
                  and not bad["ready"] and "checksum" in bad["text"] and not os.path.exists(staged), bad)
            check("the pre-release is never downloaded", not any("v99" in path for path in state["asked"]), state["asked"])
            state["checksum"] = hashlib.sha256(tarball).hexdigest()
            ws.send({"type": "check_hearth"})
            good = ws.of("hearth_release", 15)
            check("a matching release is kept and ready", good and good["ready"] and good["latest"] == "98.0.0"
                  and os.path.exists(staged) and open(staged, "rb").read() == tarball, good)
            asked = len(state["asked"])
            ws.send({"type": "check_hearth"})
            again = ws.of("hearth_release", 15)
            check("a release already kept is not downloaded again", again and again["ready"]
                  and not any(path.endswith(".tar.gz") for path in state["asked"][asked:]), state["asked"][asked:])
            check("without systemd it says why it cannot install", good and not good["can_apply"] and "systemd" in good["text"], good)
            ws.send({"type": "update_hearth"})
            error = ws.of("error")
            check("installing is refused when systemd did not start hearthd", error and "systemd" in error["text"], error)
            ws.sock.close()
        finally:
            releases.shutdown()
            server.terminate()
            server.wait()
            log.close()


def backups_and_restore(ws, tmp, on_disk):
    """The backup schedule and Restore, on the demo's uptimekuma, which has
    one archive already. hearthd looks at the schedule every second here."""
    import sqlite3
    folder = os.path.join(tmp, "data", "backups")
    stacks = os.path.dirname(os.path.dirname(on_disk))

    def archives():
        return sorted(n for n in os.listdir(folder) if n.startswith("uptimekuma-2"))

    def backups_state(want=lambda m: True):
        return ws.wait(lambda m: m["type"] == "backups" and m["id"] == "uptimekuma" and want(m))

    def make_due():
        db = sqlite3.connect(os.path.join(tmp, "data", "hearth.db"))
        db.execute("UPDATE backup_schedules SET last = last - 2 * 86400")
        db.commit()
        db.close()

    first = archives()[0]
    ws.send({"type": "backups", "id": "uptimekuma"})
    listed = backups_state()
    check("an app's backups are listed with no schedule", listed and listed["every"] == "off"
          and [f["file"] for f in listed["files"]] == [first] and listed["files"][0]["size"] > 0, listed)
    ws.send({"type": "set_backup_schedule", "id": "uptimekuma", "every": "daily"})
    daily = backups_state(lambda m: m["every"] == "daily")
    check("a daily schedule is kept, and nothing is taken at once", daily is not None and archives() == [first], daily)
    db = sqlite3.connect(os.path.join(tmp, "data", "hearth.db"))
    since = db.execute("SELECT last FROM backup_schedules WHERE app = 'uptimekuma'").fetchone()
    db.close()
    time.sleep(1.1)
    ws.send({"type": "set_backup_schedule", "id": "uptimekuma", "every": "daily"})
    backups_state(lambda m: m["every"] == "daily")
    db = sqlite3.connect(os.path.join(tmp, "data", "hearth.db"))
    again = db.execute("SELECT last FROM backup_schedules WHERE app = 'uptimekuma'").fetchone()
    db.close()
    check("choosing the same schedule again does not start the wait over", since and again == since, (since, again))

    time.sleep(1.1)  # A second apart, so the archives get different names.
    make_due()
    state, _ = ws.job("Backing up Uptime Kuma", 15)
    taken = backups_state(lambda m: len(m["files"]) == 2)
    check("a backup that is due is taken on its own", state == "done" and taken and len(archives()) == 2, (state, archives()))
    db = sqlite3.connect(os.path.join(tmp, "data", "hearth.db"))
    last = db.execute("SELECT last FROM backup_schedules WHERE app = 'uptimekuma'").fetchone()
    db.close()
    check("taking it starts the next day's wait", last and abs(last[0] - time.time()) < 30, last)

    # Old archives beyond the newest 7 go; another app's never do.
    for i in range(1, 7):
        shutil.copy(os.path.join(folder, first), os.path.join(folder, f"uptimekuma-2020010{i}-000000.tar.gz"))
    neighbour = os.path.join(folder, "uptimekuma-two-20200101-000000.tar.gz")
    shutil.copy(os.path.join(folder, first), neighbour)
    time.sleep(1.1)
    make_due()
    state, _ = ws.job("Backing up Uptime Kuma", 15)
    left = archives()
    check("the newest 7 backups are kept", state == "done" and len(left) == 7 and left[0] == "uptimekuma-20200103-000000.tar.gz"
          and os.path.exists(neighbour), left)
    os.unlink(neighbour)
    ws.send({"type": "set_backup_schedule", "id": "uptimekuma", "every": "off"})
    backups_state(lambda m: m["every"] == "off")

    # Restore: the compose file goes back to the archive's.
    original = open(on_disk).read()
    with open(on_disk, "w") as f:
        f.write(original + "# changed after the backup\n")
    ws.send({"type": "restore", "id": "uptimekuma", "file": first})
    notice = ws.wait(lambda m: m["type"] == "error" or (m["type"] == "notice" and "Restoring" in m["text"]))
    state, lines = ws.job("Restoring Uptime Kuma")
    running = ws.apps(lambda a: a["uptimekuma"]["state"] == "running")
    check("restoring puts the archive's folder back and starts the app", notice and notice["type"] == "notice"
          and state == "done" and open(on_disk).read() == original and running is not None
          and not os.path.exists(os.path.join(stacks, "uptimekuma.before-restore"))
          and not os.path.exists(os.path.join(stacks, ".restore-uptimekuma")), (notice, state, lines))

    before = open(on_disk).read()
    for name in ("../hearth.db", "jellyfin-20260101-000000.tar.gz", "uptimekuma-20260101-000000.tar.gz"):
        ws.send({"type": "restore", "id": "uptimekuma", "file": name})
        error = ws.of("error")
        check(f"restoring {name} is refused", error and ("not one of this app" in error["text"] or "no longer there" in error["text"])
              and open(on_disk).read() == before, error)

    def archive(name, members):
        with tempfile.TemporaryDirectory() as work:
            for path, text in members.items():
                os.makedirs(os.path.dirname(os.path.join(work, path)), exist_ok=True)
                with open(os.path.join(work, path), "w") as f:
                    f.write(text)
            tops = sorted({p.split("/")[0] for p in members})
            subprocess.run(["tar", "-czf", os.path.join(folder, name), "-C", work, *tops], check=True)

    archive("uptimekuma-20200101-000001.tar.gz", {"uptimekuma/compose.yaml": original, "intruder/compose.yaml": original})
    ws.send({"type": "restore", "id": "uptimekuma", "file": "uptimekuma-20200101-000001.tar.gz"})
    state, lines = ws.job("Restoring Uptime Kuma")
    check("an archive holding another folder is not restored", state == "failed" and any("more than this app" in l for l in lines)
          and open(on_disk).read() == before and not os.path.exists(os.path.join(stacks, "intruder")), lines[-1:])

    with tempfile.TemporaryDirectory() as work:
        os.symlink(stacks, os.path.join(work, "uptimekuma"))
        subprocess.run(["tar", "-czf", os.path.join(folder, "uptimekuma-20200101-000003.tar.gz"), "-C", work, "uptimekuma"], check=True)
    ws.send({"type": "restore", "id": "uptimekuma", "file": "uptimekuma-20200101-000003.tar.gz"})
    state, lines = ws.job("Restoring Uptime Kuma")
    check("an archive whose folder is a link is not restored", state == "failed" and any("not a folder" in l for l in lines)
          and open(on_disk).read() == before and not os.path.islink(os.path.dirname(on_disk)), lines[-1:])

    broken = original.replace("louislam/uptime-kuma:1", "example/will-fail")
    archive("uptimekuma-20200101-000002.tar.gz", {"uptimekuma/compose.yaml": broken})
    ws.send({"type": "restore", "id": "uptimekuma", "file": "uptimekuma-20200101-000002.tar.gz"})
    state, lines = ws.job("Restoring Uptime Kuma")
    running = ws.apps(lambda a: a["uptimekuma"]["state"] == "running")
    check("a restore that does not start puts the old folder back and starts it", state == "failed"
          and open(on_disk).read() == before and running is not None
          and not os.path.exists(os.path.join(stacks, "uptimekuma.before-restore")), (state, lines[-1:]))

    os.makedirs(os.path.join(stacks, "uptimekuma.before-restore"))
    ws.send({"type": "restore", "id": "uptimekuma", "file": first})
    error = ws.of("error")
    check("a folder left from an earlier restore is not overwritten", error and "earlier restore" in error["text"], error)
    os.rmdir(os.path.join(stacks, "uptimekuma.before-restore"))
    backups_as_root(ws, tmp, on_disk, archives)


def backups_as_root(ws, tmp, on_disk, archives):
    """A file only root may read (chmod 000 here; a container's on a real
    server) is backed up and restored as root, in fake-docker's stand-in
    for the container. Its archive is hearthd's own. The folder is read-only
    to its owner, so moving the restored folder into place and deleting the
    old one also need root."""
    folder = os.path.join(tmp, "data", "backups")
    app_dir = os.path.dirname(on_disk)
    stacks = os.path.dirname(app_dir)
    no_image = os.path.join(tmp, "data", "demo", "docker", "no-image")
    secret = os.path.join(app_dir, "db.sqlite")
    before = open(on_disk).read()
    with open(secret, "w") as f:
        f.write("rows")
    os.chmod(secret, 0)
    os.chmod(app_dir, 0o555)
    try:
        had = set(archives())
        ws.send({"type": "backup", "id": "uptimekuma"})
        state, lines = ws.job("Backing up Uptime Kuma")
        new = sorted(set(archives()) - had)
        path = os.path.join(folder, new[0]) if new else ""
        listing = subprocess.run(["tar", "-tzf", path], capture_output=True, text=True).stdout if new else ""
        check("a file only root may read is backed up as root, into an archive hearthd owns",
              state == "done" and len(new) == 1 and "uptimekuma/db.sqlite" in listing
              and os.stat(path).st_uid == os.getuid(), (state, lines[-1:], new))
        if not new:
            return

        def left_over():
            return [n for n in os.listdir(stacks) if "uptimekuma." in n or n == ".restore-uptimekuma"]

        open(no_image, "w").close()
        ws.send({"type": "restore", "id": "uptimekuma", "file": new[0]})
        state, lines = ws.job("Restoring Uptime Kuma")
        os.unlink(no_image)
        running = ws.apps(lambda a: a["uptimekuma"]["state"] == "running")
        check("a restore whose root work cannot run says the image is needed, and leaves the app as it was",
              state == "failed" and any("could not be downloaded" in l for l in lines)
              and open(on_disk).read() == before and running is not None and not left_over(), (state, lines[-1:], left_over()))

        ws.send({"type": "restore", "id": "uptimekuma", "file": new[0]})
        state, lines = ws.job("Restoring Uptime Kuma")
        running = ws.apps(lambda a: a["uptimekuma"]["state"] == "running")
        modes = [os.lstat(p).st_mode & 0o7777 if os.path.lexists(p) else None for p in (app_dir, secret)]
        check("an archive of other users' files is restored as root with its modes, and the old folder deleted as root",
              state == "done" and running is not None and modes == [0o555, 0] and not left_over(),
              (state, lines[-1:], [oct(m) if m is not None else m for m in modes], left_over()))
    finally:
        os.chmod(app_dir, 0o755)
        if os.path.exists(secret):
            os.unlink(secret)


def cloud(hearthd):
    """Cloud drives, against a token address and Graph on this machine, a
    shim rclone and a helper stand-in: the login goes only into the drive's
    own rclone config,
    the callback needs the state this server gave out, and Files opens a
    drive only while it is mounted."""
    import http.server
    import sqlite3
    asked = []

    class Provider(http.server.BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def answer(self, body):
            body = json.dumps(body).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_POST(self):
            form = urllib.parse.parse_qs(self.rfile.read(int(self.headers["Content-Length"])).decode())
            asked.append(form)
            self.answer({"access_token": "access-1", "refresh_token": "refresh-1", "expires_in": 3600, "token_type": "Bearer"})

        def do_GET(self):
            asked.append({"graph": self.path, "auth": self.headers.get("Authorization")})
            self.answer({"id": "b!drive42", "driveType": "personal"})

    provider = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Provider)
    threading.Thread(target=provider.serve_forever, daemon=True).start()
    with tempfile.TemporaryDirectory() as tmp:
        tmp = os.path.realpath(tmp)
        files, data, base, shims = (os.path.join(tmp, d) for d in ("files", "data", "cloud", "bin"))
        for d in (files, base, shims):
            os.makedirs(d)
        rclone = os.path.join(shims, "rclone")
        with open(rclone, "w") as f:
            f.write("#!/bin/sh\n")
        os.chmod(rclone, 0o755)
        sock = os.path.join(tmp, "priv.sock")
        seen, listener = helper_stand_in(sock, lambda seen: {"ok": True, "done": [seen[-1]["op"]]})
        port = free_port()
        stub = f"http://127.0.0.1:{provider.server_port}"
        env = os.environ.copy()
        env.update(PATH=shims + os.pathsep + "/usr/bin:/bin", HEARTH_PRIV_SOCKET=sock,
                   HEARTH_CLOUD_TOKEN_URL=stub + "/token", HEARTH_CLOUD_GRAPH_URL=stub, HEARTH_CLOUD_BASE=base,
                   DOCKER_HOST="unix://" + os.path.join(tmp, "no-docker.sock"))
        log = open(os.path.join(tmp, "hearthd.log"), "w")
        server = subprocess.Popen([hearthd, "--bind", f"127.0.0.1:{port}", "--web", os.path.join(ROOT, "web"),
                                   "--data", data, "--files", files, "--allow-mount"], stderr=log, env=env)
        origin = f"http://127.0.0.1:{port}"
        conf = os.path.join(data, "rclone", "photos.conf")
        tunneled = None
        try:
            _, ws = login(port)
            ws.send({"type": "cloud"})
            empty = ws.of("cloud")
            check("cloud drives start empty, with rclone found", empty and empty["rclone"] and empty["drives"] == [], empty)

            def connect(provider_id, name, secret="app-secret"):
                ws.send({"type": "connect_cloud", "provider": provider_id, "name": name, "client_id": "app-id",
                         "client_secret": secret, "origin": origin})
                return ws.wait(lambda m: m["type"] in ("cloud_authorize", "error"))

            def come_back(provider_id, state, code="the-code", said=True):
                query = urllib.parse.urlencode({"state": state, "code": code})
                status, _, _ = request(port, "GET", f"/api/cloud/{provider_id}/callback?{query}")
                return status, ws.wait(lambda m: m["type"] == "event" and "connected" in m["text"], 15 if said else 1.5)

            sent = connect("dropbox", "photos")
            url = urllib.parse.urlparse(sent["url"]) if sent and sent["type"] == "cloud_authorize" else None
            query = urllib.parse.parse_qs(url.query) if url else {}
            redirect = f"{origin}/api/cloud/dropbox/callback"
            check("connecting sends the browser to Dropbox with this server's return address",
                  url and url.netloc == "www.dropbox.com" and query.get("redirect_uri") == [redirect]
                  and query.get("client_id") == ["app-id"] and query.get("token_access_type") == ["offline"]
                  and "app-secret" not in sent["url"], sent)
            state = query.get("state", [""])[0]
            del seen[:]
            status, said = come_back("dropbox", state)
            check("the provider's return goes on to the Storage page", status == 303, status)
            check("a drive connects and says so", said and "Dropbox is connected as photos" in said["text"], said)
            check("the code is traded at the token address with the app's own id and secret",
                  asked and asked[0].get("code") == ["the-code"] and asked[0].get("redirect_uri") == [redirect]
                  and asked[0].get("client_secret") == ["app-secret"], asked)
            text = open(conf).read() if os.path.exists(conf) else ""
            check("the login goes into the drive's own rclone config, readable by Hearth alone",
                  text.startswith("[photos]\ntype = dropbox\n") and "refresh-1" in text and "app-secret" in text
                  and os.stat(conf).st_mode & 0o777 == 0o600 and os.stat(os.path.dirname(conf)).st_mode & 0o777 == 0o700, text)
            db = sqlite3.connect(os.path.join(data, "hearth.db"))
            dump = "\n".join(db.iterdump())
            db.close()
            check("the database keeps the drive but not its login", "photos" in dump and "refresh-1" not in dump
                  and "app-secret" not in dump and "access-1" not in dump)
            check("the helper lets FUSE mounts be shared, then mounts the drive",
                  seen == [{"op": "fuse_allow_other"}, {"op": "cloud_mount", "name": "photos", "mount": True}], seen)
            ws.send({"type": "cloud"})
            listed = ws.of("cloud")
            check("the drive is listed at its folder", listed and listed["drives"] == [
                {"name": "photos", "provider": "dropbox", "path": os.path.join(base, "photos"), "mounted": False}], listed)

            status, again = come_back("dropbox", state, said=False)
            check("a state already used does nothing and says nothing", status == 303 and again is None
                  and open(conf).read() == text, again)
            status, forged = come_back("dropbox", "made-up", said=False)
            check("a state this server never gave does nothing and says nothing", status == 303 and forged is None, forged)
            error = connect("dropbox", "photos")
            check("a second drive of the same name is refused", error and error["type"] == "error"
                  and "already" in error["text"], error)
            error = connect("drive", "Bad Name")
            check("a name that is not one is refused", error and error["type"] == "error" and "name" in error["text"], error)
            error = connect("drive", "spaced", secret="two words")
            check("a secret that is not one line is refused", error and error["type"] == "error", error)

            sent = connect("onedrive", "work")
            state = urllib.parse.parse_qs(urllib.parse.urlparse(sent["url"]).query)["state"][0] if sent and sent.get("url") else ""
            # Arriving under another provider's address does not count.
            status, wrong = come_back("dropbox", state, said=False)
            check("a state is only good for its own provider", wrong is None
                  and not os.path.exists(os.path.join(data, "rclone", "work.conf")), wrong)
            sent = connect("onedrive", "work")
            state = urllib.parse.parse_qs(urllib.parse.urlparse(sent["url"]).query)["state"][0] if sent and sent.get("url") else ""
            status, said = come_back("onedrive", state)
            text = open(os.path.join(data, "rclone", "work.conf")).read()
            check("OneDrive's drive id comes from Graph with the new token", said and "connected as work" in said["text"]
                  and "drive_id = b!drive42" in text and "drive_type = personal" in text
                  and {"graph": "/me/drive", "auth": "Bearer access-1"} in asked, (said, asked))

            status, body, _ = request(port, "GET", "/api/files?path=&place=cloud/photos", cookie=ws.cookie)
            check("Files does not open a drive that is not mounted", status == 409 and "not mounted" in body["error"], (status, body))
            status, body, _ = request(port, "GET", "/api/files?path=&place=cloud/nobody", cookie=ws.cookie)
            check("Files does not open a drive that is not connected", status == 404, status)
            tunneled = os.path.join(base, "photos")
            os.makedirs(tunneled)
            if subprocess.run(["mount", "-t", "tmpfs", "tmpfs", tunneled], capture_output=True).returncode == 0:
                with open(os.path.join(tunneled, "in-the-cloud.txt"), "w") as f:
                    f.write("far away")
                status, body, _ = request(port, "GET", "/api/files?path=&place=cloud/photos", cookie=ws.cookie)
                names = [e["name"] for e in body.get("entries", [])] if isinstance(body, dict) else body
                check("Files opens a mounted drive as its own root", status == 200 and names == ["in-the-cloud.txt"], (status, body))
                status, body, _ = request(port, "GET", "/api/files/raw?path=../../files&place=cloud/photos", cookie=ws.cookie)
                check("a drive's root cannot be left", status >= 400, status)
            else:
                tunneled = None
                print("skip  a mounted drive in Files: mounting needs root")

            del seen[:]
            ws.send({"type": "remove_cloud", "name": "photos"})
            gone = ws.wait(lambda m: m["type"] in ("cloud", "error") and all(d["name"] != "photos" for d in m.get("drives", [])))
            check("removing a drive unmounts it and forgets its login",
                  gone and [d["name"] for d in gone["drives"]] == ["work"] and not os.path.exists(conf)
                  and os.path.exists(os.path.join(data, "rclone", "work.conf")) and seen == [{"op": "cloud_mount", "name": "photos", "mount": False}],
                  (gone, seen))

            os.unlink(rclone)
            if shutil.which("rclone", path=env["PATH"]):
                print("skip  a missing rclone: this machine has one")
            else:
                error = connect("drive", "later")
                check("without rclone, connecting names the packages", error and error["type"] == "error"
                      and "rclone and fuse3" in error["text"], error)
            ws.sock.close()
        finally:
            if tunneled:
                subprocess.run(["umount", tunneled])
            provider.shutdown()
            listener.close()
            server.terminate()
            server.wait()
            log.close()
            if failed:
                print(open(os.path.join(tmp, "hearthd.log")).read()[-3000:])


def backup_copies(hearthd):
    """Second copies of backups, to a mounted folder (/dev/shm, a real mount
    of its own) and to a cloud drive (a shim rclone over a folder): the
    newest backup is copied, a failure is an alert until it works, and an app
    comes back from a copy alone."""
    import sqlite3
    mount = "/dev/shm"
    if not os.path.ismount(mount) or os.path.exists(os.path.join(mount, "hearth-backups")):
        print("skip  second copies: /dev/shm is not a mount to use here")
        return
    top = os.path.join(mount, "hearth-backups")
    with tempfile.TemporaryDirectory() as tmp:
        tmp = os.path.realpath(tmp)
        shims, remote = os.path.join(tmp, "bin"), os.path.join(tmp, "remote")
        os.makedirs(shims)
        os.makedirs(remote)
        with open(os.path.join(shims, "rclone"), "w") as f:
            f.write(f"""#!{sys.executable}
import json, os, shutil, sys
config, verb, args = sys.argv[2], sys.argv[3], sys.argv[4:]
if sys.argv[1] != "--config" or "[photos]" not in open(config).read():
    sys.exit("no such remote")
if os.path.exists({remote!r} + "/down"):
    sys.exit("2026/01/01 ERROR : the drive is full")
real = lambda p: os.path.join({remote!r}, p[len("photos:"):]) if p.startswith("photos:") else p
if verb == "lsjson":
    root = real(args[-1])
    if not os.path.isdir(root):
        print("directory not found", file=sys.stderr)
        sys.exit(3)
    print(json.dumps([dict(Path=os.path.relpath(os.path.join(d, n), root), Name=n, Size=os.path.getsize(os.path.join(d, n)), IsDir=False)
                      for d, _, names in os.walk(root) for n in names]))
elif verb == "copyto":
    os.makedirs(os.path.dirname(real(args[1])), exist_ok=True)
    shutil.copyfile(real(args[0]), real(args[1]))
elif verb == "deletefile":
    os.unlink(real(args[0]))
else:
    sys.exit("unknown " + verb)
""")
        os.chmod(os.path.join(shims, "rclone"), 0o755)
        env = dict(os.environ, HEARTH_COPY_MOUNT=mount, HEARTH_COPY_CHECK_SECS="1", PATH=shims + os.pathsep + os.environ["PATH"])
        try:
            with demo_hearthd(hearthd, tmp, env, "Docker API", catalog=True) as (port, data, _):
                _, ws = login(port)
                backups = os.path.join(data, "backups")
                stack = os.path.join(data, "demo", "stacks", "uptimekuma")
                compose = os.path.join(stack, "compose.yaml")
                ws.send({"type": "get_compose", "id": "uptimekuma", "store": True})
                original = ws.of("compose")["text"]
                ws.send({"type": "install", "id": "uptimekuma", "compose": original})
                ws.job("Installing Uptime Kuma")
                db = sqlite3.connect(os.path.join(data, "hearth.db"))
                db.execute("INSERT INTO cloud_drives (name, provider) VALUES ('photos', 'drive')")
                db.commit()
                db.close()
                os.makedirs(os.path.join(data, "rclone"))
                with open(os.path.join(data, "rclone", "photos.conf"), "w") as f:
                    f.write("[photos]\ntype = drive\n")

                def copies(want=lambda m: True):
                    return ws.wait(lambda m: m["type"] == "backup_copies" and want(m))

                def listed(want):
                    ws.pending = [m for m in ws.pending if m["type"] != "backups"]
                    ws.send({"type": "backups", "id": "uptimekuma"})
                    return ws.wait(lambda m: m["type"] == "backups" and want(m["files"]))

                def alert(want):
                    return ws.wait(lambda m: m["type"] == "snapshot" and any(a["key"] == "backup-copy" for a in m["alerts"]) == want)

                ws.send({"type": "backup_copies"})
                first = copies()
                keys = [p["key"] for p in first["places"]] if first else []
                check("the places for a second copy are the other mounts and the cloud drives",
                      first and first["to"] == "" and "folder:" + mount in keys and "cloud:photos" in keys, first)
                for bad in ("folder:" + tmp, "folder:/etc", "cloud:nope", "nonsense"):
                    ws.send({"type": "set_backup_copies", "to": bad})
                    error = ws.of("error")
                    check(f"{bad.replace(tmp, 'a plain folder')} is refused as a second place", error and "cannot hold backups" in error["text"], error)
                own = first["folder"]

                ws.send({"type": "backup", "id": "uptimekuma"})
                ws.job("Backing up Uptime Kuma")
                # Choosing a place copies the backup that is there already.
                ws.send({"type": "set_backup_copies", "to": "folder:" + mount})
                asked = ws.ended["quiet"]
                state, lines = ws.job(f"Copying the backup of Uptime Kuma to {mount}")
                check("copying is marked as nothing a person asked for, a backup by hand is not", ws.ended["quiet"] and not asked, ws.ended)
                here = sorted(n for n in os.listdir(backups) if n.startswith("uptimekuma-"))
                there = sorted(os.listdir(os.path.join(top, own)))
                same = there == here and all(open(os.path.join(backups, n), "rb").read() == open(os.path.join(top, own, n), "rb").read() for n in here)
                check("choosing a place copies the newest backup there, whole", state == "done" and here and same, (state, lines, here, there))
                check("the copy is readable by Hearth alone", os.stat(os.path.join(top, own)).st_mode & 0o777 == 0o700
                      and all(os.stat(os.path.join(top, own, n)).st_mode & 0o777 == 0o600 for n in there))
                both = listed(lambda files: files and files[0]["copy"])
                check("the app's backup is listed as in both places", both and both["files"][0]["here"] and both["files"][0]["copy"] == own, both)

                # Older copies go, another server's stay.
                for i in range(1, 9):
                    shutil.copy(os.path.join(backups, here[0]), os.path.join(top, own, f"uptimekuma-2020010{i}-000000.tar.gz"))
                os.makedirs(os.path.join(top, "old-box"))
                foreign = os.path.join(top, "old-box", "uptimekuma-20190101-000000.tar.gz")
                shutil.copy(os.path.join(backups, here[0]), foreign)
                time.sleep(1.1)
                ws.send({"type": "backup", "id": "uptimekuma"})
                state, _ = ws.job(f"Copying the backup of Uptime Kuma to {mount}")
                left = listed(lambda files: sum(f["copy"] == own for f in files) == 7)
                kept = sorted(os.listdir(os.path.join(top, own)))
                check("a new backup is copied on its own, and the newest 7 are kept", state == "done" and left and len(kept) == 7
                      and kept[0] == "uptimekuma-20200104-000000.tar.gz" and os.path.exists(foreign), kept)

                # The disk with Hearth on it is gone: only the copy is left.
                newest = kept[-1]
                for n in os.listdir(backups):
                    os.unlink(os.path.join(backups, n))
                with open(compose, "a") as f:
                    f.write("# changed\n")
                ws.send({"type": "restore", "id": "uptimekuma", "file": newest})
                error = ws.of("error")
                check("a backup that is only a copy is not taken for one that is here", error and "no longer there" in error["text"], error)
                ws.send({"type": "restore", "id": "uptimekuma", "file": newest, "copy": "../" + own})
                error = ws.of("error")
                check("a folder that was not listed is refused", error and "no longer there" in error["text"], error)
                ws.send({"type": "restore", "id": "uptimekuma", "file": newest, "copy": own})
                fetched, _ = ws.job("Fetching the backup of Uptime Kuma")
                state, lines = ws.job("Restoring Uptime Kuma")
                check("a backup that is only a copy is fetched and restored", fetched == "done" and state == "done"
                      and open(compose).read() == original and os.path.exists(os.path.join(backups, newest)), (fetched, state, lines[-1:]))

                ws.send({"type": "remove", "id": "uptimekuma", "delete_data": True})
                ws.job("Removing Uptime Kuma")
                for n in os.listdir(backups):
                    os.unlink(os.path.join(backups, n))
                ws.pending = []
                ws.send({"type": "backup_copies"})
                gone = copies(lambda m: m["lost"])
                lost = gone["lost"][0] if gone else {}
                check("an app that is not installed is offered from its newest copy", lost.get("id") == "uptimekuma"
                      and lost["file"] == newest and lost["copy"] == own, gone)
                ws.send({"type": "restore", "id": "uptimekuma", "file": newest, "copy": own})
                state, lines = ws.job("Restoring Uptime Kuma")
                back = ws.apps(lambda a: a.get("uptimekuma", {}).get("state") == "running")
                check("it comes back from the copy alone", state == "done" and back is not None and open(compose).read() == original, (state, lines[-1:]))
                check("and is no longer offered", copies(lambda m: not m["lost"]) is not None)

                # The cloud drive, which refuses at first.
                open(os.path.join(remote, "down"), "w").close()
                ws.pending = []
                ws.send({"type": "set_backup_copies", "to": "cloud:photos"})
                raised = alert(True)
                said = copies(lambda m: m["problem"])
                check("a copy that fails is an alert that says why", raised and said and "the drive is full" in said["problem"], said)
                ws.pending = []
                os.unlink(os.path.join(remote, "down"))
                state, _ = ws.job("Copying the backup of Uptime Kuma to photos")
                check("it is tried again on its own, and working resolves the alert", state == "done" and alert(False) is not None
                      and os.path.exists(os.path.join(remote, "hearth-backups", own, newest)), state)
                os.unlink(os.path.join(backups, newest))
                ws.send({"type": "restore", "id": "uptimekuma", "file": newest, "copy": own})
                fetched, lines = ws.job("Fetching the backup of Uptime Kuma")
                state, _ = ws.job("Restoring Uptime Kuma")
                check("a backup is fetched from a cloud drive", fetched == "done" and state == "done"
                      and os.stat(os.path.join(backups, newest)).st_mode & 0o777 == 0o600, (fetched, lines[-1:], state))
                ws.send({"type": "set_backup_copies", "to": ""})
                off = copies(lambda m: m["to"] == "")
                check("copying can be turned off, and the copies stay", off is not None and os.path.exists(os.path.join(top, own, newest)), off)
                ws.sock.close()
        finally:
            shutil.rmtree(top, ignore_errors=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    target = os.environ.get("CARGO_TARGET_DIR", os.path.join(ROOT, "target"))
    parser.add_argument("--hearthd", default=os.path.join(target, "debug", "hearthd"))
    args = parser.parse_args()
    if not os.path.exists(args.hearthd):
        sys.exit(f"check-server: {args.hearthd} is missing; run cargo build -p hearthd -p fake-docker")

    engine_down_is_reported(args.hearthd)
    interrupted_jobs(args.hearthd)
    engine_too_old_then_recovers(args.hearthd)
    catalog_identity(args.hearthd)
    engine_routing(args.hearthd)
    store_sources(args.hearthd)
    install_checks(args.hearthd)
    custom_install(args.hearthd)
    store_updates(args.hearthd)
    store_settings(args.hearthd)
    crashes(args.hearthd)
    privileged_helper(args.hearthd)
    agent_relay(args.hearthd)
    app_names(args.hearthd)
    disks(args.hearthd)
    pool(args.hearthd)
    shares(args.hearthd)
    accounts(args.hearthd)
    self_update(args.hearthd)
    cloud(args.hearthd)
    backup_copies(args.hearthd)
    port = free_port()
    with tempfile.TemporaryDirectory() as tmp:
        files = os.path.join(tmp, "shared")
        os.makedirs(os.path.join(files, "docs"))
        with open(os.path.join(files, "docs", "note.txt"), "w") as f:
            f.write("hello")
        with open(os.path.join(tmp, "secret.txt"), "w") as f:
            f.write("outside")
        command = [args.hearthd, "--demo", "--bind", f"127.0.0.1:{port}", "--web", os.path.join(ROOT, "web"),
                   "--catalog", os.path.join(ROOT, "catalog"), "--data", os.path.join(tmp, "data"),
                   "--files", files, "--allow-terminal", "--allow-power"]
        log = open(os.path.join(tmp, "hearthd.log"), "w")
        env = dict(os.environ, HEARTH_BACKUP_CHECK_SECS="1")
        server = subprocess.Popen(command, stderr=log, env=env)
        try:
            listening(port)
            run(port, tmp, files)
            # Sessions and history must survive a restart.
            server.terminate()
            server.wait()
            server = subprocess.Popen(command, stderr=log, env=env)
            listening(port)
            after_restart(port)
        finally:
            server.terminate()
            server.wait()
            log.close()
            if failed:
                print("--- hearthd output ---")
                print(open(os.path.join(tmp, "hearthd.log")).read()[-3000:])
    sys.exit(1 if failed else 0)


COOKIE = None


def run(port, tmp, files):
    global COOKIE
    # ---- Login ------------------------------------------------------------
    check("the socket refuses anyone not logged in", Socket(port, None).status == 401)
    status, _, set_cookie = request(port, "POST", "/api/setup", {"password": PASSWORD})
    COOKIE = (set_cookie or "").split(";")[0]
    check("first run sets the password and logs in", status == 200 and COOKIE.startswith("hearth_session="))
    check("a page from another site cannot open the socket", Socket(port, COOKIE, origin="http://evil.example").status == 403)
    ws = Socket(port, COOKIE)
    check("the socket opens with a session", ws.status == 101, ws.status)

    hello = ws.of("hello")
    check("hello describes the server", hello and hello["demo"] and hello["version"] == 14
          and hello["caps"] == {"terminal": True, "files": True, "power": True, "mount": False, "agent": False}, hello and hello["caps"])

    # ---- Apps -------------------------------------------------------------
    apps = ws.apps(lambda a: len(a) == 8 and a["immich"]["mem"] > 0, 20)
    check("eight apps, with per-app CPU and memory", apps is not None, apps and sorted(apps))
    immich = apps["immich"]
    check("a Compose project is one app with all its containers",
          immich["stack"] and len(immich["containers"]) == 2 and immich["state"] == "running" and immich["port"] == 2283,
          [c["name"] for c in immich["containers"]])
    check("a stopped container is a stopped app", apps["qbittorrent"]["state"] == "stopped")
    check("an app is called what the store calls it", apps["pihole"]["name"] == "Pi-hole" and apps["qbittorrent"]["name"] == "qBittorrent",
          (apps["pihole"]["name"], apps["qbittorrent"]["name"]))
    check("names, categories and ports are worked out",
          (apps["home-assistant"]["name"], apps["jellyfin"]["category"], apps["jellyfin"]["port"]) == ("Home Assistant", "Media", 8096))

    ws.send({"type": "set_app", "id": "jellyfin", "running": False})
    check("stopping an app", ws.apps(lambda a: a["jellyfin"]["state"] == "stopped") is not None)
    event = ws.wait(lambda m: m["type"] == "event" and m["text"] == "Jellyfin stopped")
    check("the stop is reported as an event", event is not None)
    ws.send({"type": "set_app", "id": "immich", "running": False})
    stopped = ws.apps(lambda a: a["immich"]["state"] == "stopped")
    check("stopping a stack stops every container", stopped and all(c["state"] == "exited" for c in stopped["immich"]["containers"]))
    ws.send({"type": "set_app", "id": "immich", "running": True})
    ws.send({"type": "set_app", "id": "jellyfin", "running": True})
    check("starting them again", ws.apps(lambda a: a["immich"]["state"] == "running" and a["jellyfin"]["state"] == "running") is not None)
    ws.send({"type": "restart", "id": "pihole"})
    check("restarting an app is reported", ws.wait(lambda m: m["type"] == "event" and m["text"] == "Pi-hole restarted") is not None)
    ws.send({"type": "set_app", "id": "nope", "running": True})
    error = ws.of("error")
    check("an unknown app is refused with a reason", error and "no longer exists" in error["text"], error)

    ws.send({"type": "pin", "id": "jellyfin", "pinned": True})
    check("pinning an app", ws.apps(lambda a: a["jellyfin"]["pinned"]) is not None)

    # ---- Details and logs ---------------------------------------------------
    ws.send({"type": "watch", "id": "immich"})
    detail = ws.of("app_detail")
    database = next((c for c in detail["containers"] if "database" in c["name"]), None) if detail else None
    env = dict(database["env"]) if database else {}
    check("an app's details arrive when its page opens", detail and len(detail["containers"]) == 2
          and detail["containers"][1]["ports"] == [{"host": 2283, "container": 2283, "proto": "tcp"}], detail)
    check("secrets in the environment are masked", env.get("POSTGRES_PASSWORD") == "••••••••" and env.get("TZ") == "Etc/UTC", env)
    first = ws.of("log")
    # The backlog can arrive in more than one message, as docker writes it.
    while first and len(first["lines"]) <= 10:
        more = ws.of("log", 1.0)
        if more is None:
            break
        first["lines"] += more["lines"]
    check("its recent logs arrive, labelled per container", first and first["id"] == "immich" and len(first["lines"]) > 10
          and all(l.startswith(("immich-server-1 | ", "immich-database-1 | ")) for l in first["lines"]), first and first["lines"][:1])
    more = ws.of("log", 6)
    check("new log lines keep streaming", more is not None and len(more["lines"]) >= 1)
    # `docker logs` ends with the container, which keeps its id over a restart.
    ws.send({"type": "set_app", "id": "immich", "running": False})
    ws.apps(lambda a: a["immich"]["state"] == "stopped")
    ws.wait(lambda m: False, 1.0)
    ws.pending = [m for m in ws.pending if m["type"] != "log"]
    ws.send({"type": "set_app", "id": "immich", "running": True})
    ws.apps(lambda a: a["immich"]["state"] == "running")
    # The first lines after the start, then ones printed later.
    again = [ws.of("log", 6), ws.of("log", 6), ws.of("log", 6)]
    check("logs go on after the app was stopped and started", all(again), again)
    ws.send({"type": "watch", "id": None})
    # Read what was already on its way before the server heard that.
    ws.wait(lambda m: False, 1.0)
    ws.pending = [m for m in ws.pending if m["type"] not in ("log", "app_detail")]
    check("logs stop when the page closes", ws.of("log", 4.5) is None)

    # ---- Updates ------------------------------------------------------------
    ws.send({"type": "check_updates"})
    flagged = ws.apps(lambda a: a["pihole"]["update"] and a["nextcloud"]["update"], 30)
    check("newer images are found by comparing digests", flagged is not None and not flagged["jellyfin"]["update"])
    ws.send({"type": "update", "id": "pihole"})
    error = ws.of("error")
    check("a container not made with Compose cannot be updated, and says why", error and "not created with Compose" in error["text"], error)

    # ---- Store, install, edit, back up, remove -------------------------------
    ws.send({"type": "store"})
    store = ws.of("store")
    catalog = {a["id"]: a for a in store["apps"]} if store else {}
    check("the catalog lists its apps", len(catalog) == 12 and catalog["uptimekuma"]["name"] == "Uptime Kuma"
          and catalog["uptimekuma"]["port"] == 3001 and not catalog["uptimekuma"]["installed"], sorted(catalog))
    up = catalog.get("uptimekuma") or {}
    check("a bundled app has no store id and opens over http on its mapped port",
          up.get("store_id") is None and open_url(up) == "http://box:3001" and not up.get("unavailable"), up)
    ws.send({"type": "get_compose", "id": "uptimekuma", "store": True})
    compose = ws.of("compose")
    check("a catalog app's compose file can be read before installing", compose and "louislam/uptime-kuma" in compose["text"]
          and compose["path"].endswith("stacks/uptimekuma/compose.yaml"), compose and compose["path"])
    ws.send({"type": "install", "id": "uptimekuma", "compose": compose["text"]})
    state, lines = ws.job("Installing Uptime Kuma")
    check("installing runs as a job that shows its commands", state == "done" and any("compose" in l and "up --detach" in l for l in lines), lines[:2])
    installed = ws.apps(lambda a: "uptimekuma" in a and a["uptimekuma"]["state"] == "running")
    app = installed and installed["uptimekuma"]
    check("the installed app is managed, named and has its icon", app and app["managed"] and app["name"] == "Uptime Kuma"
          and app["port"] == 3001 and app["icon"].endswith("uptime-kuma.png"), app)
    on_disk = os.path.join(tmp, "data", "demo", "stacks", "uptimekuma", "compose.yaml")
    check("its compose file on disk is the plain file", os.path.exists(on_disk) and open(on_disk).read() == compose["text"])
    ws.send({"type": "install", "id": "uptimekuma", "compose": compose["text"]})
    error = ws.of("error")
    check("installing twice is refused", error and "already installed" in error["text"], error)

    ws.send({"type": "save_compose", "id": "uptimekuma", "text": "services: [oops"})
    error = ws.of("error")
    check("a broken compose file is refused and not written", error and "YAML" in error["text"] and open(on_disk).read() == compose["text"], error)
    edited = compose["text"].replace('"3001:3001"', '"3002:3001"')
    ws.send({"type": "save_compose", "id": "uptimekuma", "text": edited})
    state, _ = ws.job("Applying changes to Uptime Kuma")
    changed = ws.apps(lambda a: a["uptimekuma"]["containers"] and a["uptimekuma"]["state"] == "running")
    ws.send({"type": "watch", "id": "uptimekuma"})
    detail = ws.of("app_detail")
    ws.send({"type": "watch", "id": None})
    check("editing the compose file applies it", state == "done" and changed is not None and detail
          and detail["containers"][0]["ports"][0]["host"] == 3002 and detail["compose_path"] == on_disk, detail)

    ws.send({"type": "set_app", "id": "uptimekuma", "running": False})
    ws.apps(lambda a: a["uptimekuma"]["state"] == "stopped")
    ws.send({"type": "update", "id": "uptimekuma"})
    state, lines = ws.job("Updating Uptime Kuma")
    check("updating pulls, then recreates", state == "done" and any(" pull" in l for l in lines) and any("Pulled" in l for l in lines), lines[:3])

    ws.send({"type": "check_updates"})
    flagged = ws.apps(lambda a: a["pihole"]["update"] and a["nextcloud"]["update"])
    check("apps with a newer image are marked", flagged is not None)
    ws.send({"type": "update_all"})
    said = ws.wait(lambda m: m["type"] == "notice" and "Compose" in m["text"])
    check("updating everything names the apps Hearth cannot update, once", said and said["text"]
          == "Nextcloud and Pi-hole were not created with Compose, so Hearth cannot recreate them. Update them the way you created them.", said)

    ws.send({"type": "backup", "id": "uptimekuma"})
    state, lines = ws.job("Backing up Uptime Kuma")
    backups = os.listdir(os.path.join(tmp, "data", "backups"))
    check("a backup archive is written", state == "done" and len(backups) == 1 and backups[0].startswith("uptimekuma-") and backups[0].endswith(".tar.gz"), (state, lines, backups))
    listing = subprocess.run(["tar", "-tzf", os.path.join(tmp, "data", "backups", backups[0])], capture_output=True, text=True).stdout if backups else ""
    check("the archive holds the app's folder", "uptimekuma/compose.yaml" in listing, listing.strip())
    backups_and_restore(ws, tmp, on_disk)

    broken = compose["text"].replace("louislam/uptime-kuma:1", "example/will-fail")
    ws.send({"type": "save_compose", "id": "uptimekuma", "text": broken})
    state, lines = ws.job("Applying changes to Uptime Kuma")
    check("a failing job ends as failed and keeps Docker's own message", state == "failed" and any("pull access denied" in l for l in lines), lines[-2:])

    ws.send({"type": "remove", "id": "uptimekuma", "delete_data": False})
    state, _ = ws.job("Removing Uptime Kuma")
    gone = ws.apps(lambda a: "uptimekuma" not in a)
    folder = os.path.dirname(on_disk)
    check("removing takes it down but keeps its data folder", state == "done" and gone is not None and os.path.isdir(folder) and not os.path.exists(on_disk))
    ws.send({"type": "remove", "id": "jellyfin", "delete_data": True})
    error = ws.of("error")
    check("an app Hearth does not manage cannot be removed", error and "does not manage" in error["text"], error)
    ws.send({"type": "install", "id": "../x", "compose": "services: {a: {image: b}}"})
    error = ws.of("error")
    check("a made-up catalog id is refused", error and "not in the catalog" in error["text"], error)

    # ---- History, settings, power --------------------------------------------
    time.sleep(1.2)
    ws.send({"type": "history", "range": "hour"})
    history = ws.of("history")
    check("history answers with points", history and history["range"] == "hour" and isinstance(history["points"], list), history and len(history["points"]))
    ws.send({"type": "set_notify", "url": "not a url"})
    error = ws.of("error")
    check("a bad notification address is refused", error and "https://" in error["text"], error)
    ws.send({"type": "set_notify", "url": "http://127.0.0.1:9/hearth"})
    settings = ws.of("settings")
    check("a notification address is saved", settings and settings["notify_url"] == "http://127.0.0.1:9/hearth")
    ws.send({"type": "test_notify"})
    error = ws.of("error", 15)
    check("a test to an address that is down says it was not delivered", error and "not delivered" in error["text"], error)
    ws.send({"type": "set_notify", "url": ""})
    ws.of("settings")
    ws.send({"type": "power", "action": "restart"})
    notice = ws.wait(lambda m: m["type"] == "notice" and "demo mode" in m["text"])
    check("power is simulated in demo mode", notice is not None)

    # ---- Files ----------------------------------------------------------------
    status, _, _ = request(port, "GET", "/api/files?path=")
    check("files need a login", status == 401, status)
    status, listing, _ = request(port, "GET", "/api/files?path=", cookie=COOKIE)
    check("the shared folder is listed", status == 200 and [e["name"] for e in listing["entries"]] == ["docs"] and listing["entries"][0]["dir"], listing)
    status, body, _ = request(port, "GET", "/api/files/raw?path=docs/note.txt", cookie=COOKIE)
    check("a file downloads", status == 200 and body == b"hello", body)
    for escape in ["../secret.txt", "docs/../../secret.txt", "/etc/passwd"]:
        status, body, _ = request(port, "GET", "/api/files/raw?path=" + escape, cookie=COOKIE)
        check(f"reading {escape} is refused", status == 400 and b"outside" not in json.dumps(body).encode(), status)
    status, _, _ = request(port, "POST", "/api/files/raw?path=docs/up.bin", body=b"\x00\x01binary", cookie=COOKIE)
    check("a file uploads", status == 200 and open(os.path.join(files, "docs", "up.bin"), "rb").read() == b"\x00\x01binary")
    status, _, _ = request(port, "POST", "/api/files/raw?path=docs/up.bin", body=b"again", cookie=COOKIE)
    check("an upload does not overwrite", status == 409)
    status, _, _ = request(port, "POST", "/api/files/raw?path=docs/x.bin", body=b"x", cookie=COOKIE, headers={"Origin": "http://evil.example"})
    check("another site cannot upload", status == 403 and not os.path.exists(os.path.join(files, "docs", "x.bin")))
    request(port, "POST", "/api/files", {"op": "mkdir", "path": "docs/new"}, cookie=COOKIE)
    request(port, "POST", "/api/files", {"op": "rename", "path": "docs/up.bin", "to": "docs/new/moved.bin"}, cookie=COOKIE)
    check("folders are made and files renamed", os.path.exists(os.path.join(files, "docs", "new", "moved.bin")))
    status, _, _ = request(port, "POST", "/api/files", {"op": "delete", "path": "docs/new"}, cookie=COOKIE)
    check("a folder is deleted", status == 200 and not os.path.exists(os.path.join(files, "docs", "new")))
    status, _, _ = request(port, "POST", "/api/files", {"op": "delete", "path": ""}, cookie=COOKIE)
    check("the shared folder itself cannot be deleted", status == 400 and os.path.isdir(files))

    # Copy and move, one at a time and as a multi-select.
    status, _, _ = request(port, "POST", "/api/files", {"op": "copy", "path": "docs", "to": "copied"}, cookie=COOKIE)
    check("a folder is copied", status == 200 and open(os.path.join(files, "copied", "note.txt")).read() == "hello", status)
    status, body, _ = request(port, "POST", "/api/files", {"op": "copy", "path": "docs/note.txt", "to": "copied/note.txt"}, cookie=COOKIE)
    check("a copy does not overwrite", status == 400, body)
    request(port, "POST", "/api/files", {"op": "mkdir", "path": "box"}, cookie=COOKIE)
    status, _, _ = request(port, "POST", "/api/files", {"op": "rename", "paths": ["copied/note.txt"], "to": "box"}, cookie=COOKIE)
    check("a selection moves into a folder", status == 200 and os.listdir(os.path.join(files, "box")) == ["note.txt"]
          and not os.path.exists(os.path.join(files, "copied", "note.txt")), status)
    status, body, _ = request(port, "POST", "/api/files", {"op": "copy", "paths": ["docs/note.txt", "box/note.txt"], "to": "copied"}, cookie=COOKIE)
    check("a selection copies, and a clash is reported by name", status == 400 and "box/note.txt" in body["error"]
          and "docs/note.txt" not in body["error"] and os.path.isfile(os.path.join(files, "copied", "note.txt")), body)
    status, _, _ = request(port, "POST", "/api/files", {"op": "delete", "paths": ["copied", "box"]}, cookie=COOKIE)
    check("a selection is deleted", status == 200 and not os.path.exists(os.path.join(files, "copied")) and not os.path.exists(os.path.join(files, "box")), status)

    # Text files: write a new one, read it back, edit it.
    status, _, _ = request(port, "PUT", "/api/files/text?path=docs/todo.md", {"text": "# Todo\n"}, cookie=COOKIE)
    status2, body, _ = request(port, "GET", "/api/files/text?path=docs/todo.md", cookie=COOKIE)
    check("a text file is written and read", status == 200 and status2 == 200 and body["text"] == "# Todo\n", body)
    os.chmod(os.path.join(files, "docs", "todo.md"), 0o600)
    request(port, "PUT", "/api/files/text?path=docs/todo.md", {"text": "done"}, cookie=COOKIE)
    check("a text file is edited in place and keeps its mode", open(os.path.join(files, "docs", "todo.md")).read() == "done"
          and os.stat(os.path.join(files, "docs", "todo.md")).st_mode & 0o777 == 0o600)
    status, _, _ = request(port, "PUT", "/api/files/text?path=docs/todo.md", {"text": "", "new": True}, cookie=COOKIE)
    check("a new text file does not replace one with its name", status == 409 and open(os.path.join(files, "docs", "todo.md")).read() == "done", status)
    with open(os.path.join(files, "docs", "blob.bin"), "wb") as f:
        f.write(b"\xff\xfe\x00")
    status, _, _ = request(port, "GET", "/api/files/text?path=docs/blob.bin", cookie=COOKIE)
    check("a binary file is not opened as text", status == 400, status)
    status, _, _ = request(port, "PUT", "/api/files/text?path=../escape.txt", {"text": "x"}, cookie=COOKIE)
    check("text cannot be written outside", status == 400 and not os.path.exists(os.path.join(tmp, "escape.txt")))

    # Pictures carry an image type.
    with open(os.path.join(files, "docs", "pic.png"), "wb") as f:
        f.write(b"\x89PNG\r\n\x1a\n")
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
    conn.request("GET", "/api/files/raw?path=docs/pic.png", headers={"Cookie": COOKIE})
    reply = conn.getresponse()
    reply.read()
    check("a picture is served as an image", reply.getheader("Content-Type") == "image/png", reply.getheader("Content-Type"))

    # Folder size and name search.
    status, body, _ = request(port, "GET", "/api/files/size?path=docs", cookie=COOKIE)
    check("a folder's size is counted", status == 200 and body["bytes"] == 5 + 4 + 3 + 8 and body["complete"], body)
    status, body, _ = request(port, "GET", "/api/files/search?q=TODO", cookie=COOKIE)
    check("a name is found", status == 200 and body["results"] == [{"path": "docs/todo.md", "dir": False}] and body["complete"], body)

    # A zip of a selection, and a path outside is refused.
    def archive(paths, cookie=COOKIE):
        form = urllib.parse.urlencode({"paths": json.dumps(paths)}).encode()
        return request(port, "POST", "/api/files/archive", form, cookie=cookie,
                       headers={"Content-Type": "application/x-www-form-urlencoded"})
    status, body, _ = archive(["docs"])
    names = sorted(zipfile.ZipFile(io.BytesIO(body)).namelist()) if status == 200 else body
    check("a folder downloads as a zip", names == ["docs/", "docs/blob.bin", "docs/note.txt", "docs/pic.png", "docs/todo.md"], names)
    status, _, _ = archive(["docs", "../secret.txt"])
    check("a zip with a path outside is refused", status == 400, status)
    status, _, _ = archive(["docs"], cookie=None)
    check("a zip needs a login", status == 401, status)

    # A link inside the folder that leads out: deleting it removes the link.
    os.symlink(tmp, os.path.join(files, "out"))
    request(port, "POST", "/api/files", {"op": "delete", "path": "out"}, cookie=COOKIE)
    check("deleting a link leaves what it points at", not os.path.lexists(os.path.join(files, "out"))
          and os.path.exists(os.path.join(tmp, "secret.txt")))

    # Share links: no login to download, read-only, revocable.
    status, body, _ = request(port, "POST", "/api/files/share", {"path": "docs/todo.md"}, cookie=COOKIE)
    url, share = (body["url"], body["share"]) if status == 200 else (None, body)
    check("a share link is made for a day", status == 200 and url.startswith("/s/") and len(url) == 3 + 64
          and abs(share["expires"] - time.time() - 86400) < 60 and not share["write"], body)
    status, body, _ = request(port, "GET", url)
    check("a share link downloads without a login", status == 200 and body == b"done", body)
    for method in ["POST", "PUT", "DELETE"]:
        status, _, _ = request(port, method, url + "?name=x.txt", body=b"x")
        check(f"{method} on a read-only link is refused", status == 403, status)
    status, body, _ = request(port, "POST", "/api/files/share", {"path": "docs", "days": 8}, cookie=COOKIE)
    check("a link cannot last past 7 days", status == 400, body)
    status, body, _ = request(port, "POST", "/api/files/share", {"path": "../secret.txt"}, cookie=COOKIE)
    check("no link is made for a path outside", status == 400, body)
    status, body, _ = request(port, "POST", "/api/files/share", {"path": "docs", "days": 2, "write": True}, cookie=COOKIE)
    folder_url = body["url"]
    status, body, _ = request(port, "GET", folder_url)
    names = sorted(zipfile.ZipFile(io.BytesIO(body)).namelist()) if status == 200 else body
    check("a folder link downloads a zip", "docs/todo.md" in names, names)
    status, _, _ = request(port, "POST", folder_url + "?name=dropped.txt", body=b"hi")
    status2, _, _ = request(port, "POST", folder_url + "?name=../dropped.txt", body=b"hi")
    check("a writable folder link takes a new file, by plain name only", status == 200 and status2 == 400
          and open(os.path.join(files, "docs", "dropped.txt")).read() == "hi", (status, status2))
    status, body, _ = request(port, "GET", "/api/files/share", cookie=COOKIE)
    check("links are listed", status == 200 and [s["path"] for s in body["shares"]] == ["docs/todo.md", "docs"], body)
    status, _, _ = request(port, "HEAD", folder_url)
    check("HEAD on a folder link builds no zip", status == 200, status)
    request(port, "POST", "/api/files", {"op": "rename", "path": "docs/todo.md", "to": "docs/todo-old.md"}, cookie=COOKIE)
    request(port, "POST", "/api/files", {"op": "rename", "path": "docs/todo-old.md", "to": "docs/todo.md"}, cookie=COOKIE)
    status, _, _ = request(port, "GET", url)
    status2, body, _ = request(port, "GET", "/api/files/share", cookie=COOKIE)
    check("moving a shared file revokes its link, and only its link", status == 404 and status2 == 200
          and [s["path"] for s in body["shares"]] == ["docs"], (status, body))
    request(port, "POST", "/api/files", {"op": "delete", "path": "docs/dropped.txt"}, cookie=COOKIE)
    status, _, _ = request(port, "GET", folder_url)
    check("deleting something inside a shared folder keeps the folder's link", status == 200, status)
    request(port, "POST", "/api/files", {"op": "rename", "path": "docs", "to": "docs-old"}, cookie=COOKIE)
    request(port, "POST", "/api/files", {"op": "rename", "path": "docs-old", "to": "docs"}, cookie=COOKIE)
    status, _, _ = request(port, "GET", folder_url)
    check("moving a shared folder revokes its link", status == 404, status)
    request(port, "DELETE", f"/api/files/share?id={share['id']}", cookie=COOKIE)
    status, _, _ = request(port, "GET", url)
    check("a revoked link is gone", status == 404, status)
    status, _, _ = request(port, "GET", "/s/" + "0" * 64)
    check("an unknown link is gone", status == 404, status)

    # ---- Terminal --------------------------------------------------------------
    check("the terminal needs a login", Socket(port, None, "/ws/term").status == 401)
    term = Socket(port, COOKIE, "/ws/term")
    term.send({"cols": 100, "rows": 30})
    term.send_bytes(b"echo hearth-$((6*7))\n")
    output = b""
    deadline = time.time() + 8
    while time.time() < deadline and b"hearth-42" not in output:
        frame = term.raw(1.0)
        if frame and frame[0] == 0x2:
            output += frame[1]
    check("the terminal runs a real shell", b"hearth-42" in output, output[-80:])
    term.sock.close()
    check("a terminal for an unknown container is refused", Socket(port, COOKIE, "/ws/term?container=nope").status == 404)
    # A shell lives no longer than the session that opened it.
    status, _, set_cookie = request(port, "POST", "/api/login", {"password": PASSWORD})
    short = (set_cookie or "").split(";")[0]
    term = Socket(port, short, "/ws/term")
    term.send_bytes(b"echo up-$((6*7))\n")
    output, deadline = b"", time.time() + 8
    while time.time() < deadline and b"up-42" not in output:
        frame = term.raw(1.0)
        if frame and frame[0] == 0x2:
            output += frame[1]
    request(port, "POST", "/api/logout", {}, cookie=short)
    term.send_bytes(b"echo still-$((6*7))\n")
    output, closed, deadline = b"", False, time.time() + 10
    while time.time() < deadline and not closed:
        try:
            frame = term.raw(1.0)
        except (ConnectionError, OSError):
            closed = True
            break
        if frame and frame[0] == 0x8:
            closed = True
        elif frame and frame[0] == 0x2:
            output += frame[1]
    check("logging out ends a terminal that is open", status == 200 and closed and b"still-42" not in output,
          (status, closed, output[-60:]))

    # ---- Password ---------------------------------------------------------------
    status, body, _ = request(port, "POST", "/api/password", {"current": "wrong wrong", "new": "another password"}, cookie=COOKIE)
    check("changing the password needs the current one", status == 401, body)
    status, _, _ = request(port, "POST", "/api/password", {"current": PASSWORD, "new": "another password"}, cookie=COOKIE)
    status2, _, _ = request(port, "POST", "/api/login", {"password": "another password"})
    check("the password changes", status == 200 and status2 == 200)
    ws.sock.close()


def after_restart(port):
    status, session, _ = request(port, "GET", "/api/session", cookie=COOKIE)
    check("the session survives a restart", status == 200 and session["authed"], session)
    ws = Socket(port, COOKIE)
    hello = ws.of("hello")
    texts = [e["text"] for e in hello["events"]] if hello else []
    # The page gets the newest 30; these come late in the run.
    check("the activity log survives a restart", "The server is restarting (simulated)" in texts
          and any("was restored from" in t for t in texts), texts[-3:])
    apps = ws.apps(lambda a: len(a) >= 8)
    check("pins survive a restart", apps and apps["jellyfin"]["pinned"])
    check("so does which apps have an update", apps and apps["pihole"]["update"] and apps["nextcloud"]["update"])
    ws.sock.close()


if __name__ == "__main__":
    main()
