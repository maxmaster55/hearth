#!/usr/bin/env python3
"""Talk to `beacond --demo` the way the page does and check what it answers.

Usage, from the project root, after `cargo build -p beacond` and
`sh scripts/build-web.sh`:

    python3 scripts/check-net-server.py [--beacond PATH]

Covers login, the draft, apply with its countdown, keep, the automatic
undo, what survives a restart, and that the VPN key never leaves the
server. Needs only python3.
"""

import argparse
import importlib.util
import json
import os
import socket
import subprocess
import sys
import tempfile
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

# The WebSocket client and HTTP helper are the ones Hearth's check uses.
_spec = importlib.util.spec_from_file_location("check_server", os.path.join(ROOT, "scripts", "check-server.py"))
base = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(base)
Socket, request, free_port, check, PASSWORD = base.Socket, base.request, base.free_port, base.check, base.PASSWORD

TV = "a8:23:fe:91:0c:5e"


def answers(port, timeout=20.0):
    """Waits for beacond to listen; a busy machine takes a while to start it."""
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            socket.create_connection(("127.0.0.1", port), 1).close()
            return
        except OSError:
            time.sleep(0.05)


def staged(ws, want=lambda s: True, timeout=10.0):
    """The first draft report for which `want` is true."""
    return ws.wait(lambda m: m["type"] == "staged" and want(m), timeout)


def set_draft(ws, config):
    ws.send({"type": "set_draft", "config": config})


def run(port):
    check("the socket refuses anyone not logged in", Socket(port, None).status == 401)
    status, _, set_cookie = request(port, "POST", "/api/setup", {"password": PASSWORD})
    cookie = (set_cookie or "").split(";")[0]
    check("first run sets the password and logs in", status == 200 and cookie.startswith("beacon_session="), cookie[:20])
    check("a page from another site cannot open the socket", Socket(port, cookie, origin="http://evil.example").status == 403)
    hearth = cookie.replace("beacon_session=", "hearth_session=")
    check("a Hearth session is not a Beacon session", Socket(port, hearth).status == 401)
    ws = Socket(port, cookie)
    check("the socket opens with a session", ws.status == 101, ws.status)

    hello = ws.of("hello")
    check("hello says this is the demo and lists the programs", hello and hello["demo"] and hello["version"] == 2
          and {t["name"] for t in hello["tools"]} >= {"nft", "dnsmasq", "hostapd"}, hello)
    snap = ws.wait(lambda m: m["type"] == "snapshot" and len(m["devices"]) >= 9, 12)
    check("the snapshot lists the network's devices", snap is not None)
    names = {d["hostname"]: d for d in snap["devices"]} if snap else {}
    check("devices carry maker, kind and medium", names.get("lgwebostv", {}).get("vendor") == "LG Electronics"
          and names["lgwebostv"]["kind"] == "tv" and names["lgwebostv"]["medium"] == "wifi5", names.get("lgwebostv"))
    snap = ws.wait(lambda m: m["type"] == "snapshot" and m["internet"]["down"] > 0 and m["internet"]["latency_ms"], 15)
    check("traffic and latency are measured", snap is not None)
    check("interfaces have their roles", snap and {l["name"]: l["role"] for l in snap["links"]}.get("enp1s0") == "internet")

    first = staged(ws)
    config = first["draft"]
    check("nothing waits at the start", first["changes"] == [] and first["confirm"] is None and first["applied"] == config)
    check("the VPN's private key is never sent", config["vpn"]["private_key"] == "" and len(config["vpn"]["public_key"]) == 44)

    # ---- The draft ---------------------------------------------------------
    bad = json.loads(json.dumps(config))
    bad["wan"]["mtu"] = 12
    set_draft(ws, bad)
    error = ws.of("error")
    check("an invalid draft is refused with the reason", error and "576" in error["text"], error)
    check("and the draft is unchanged", staged(ws)["draft"]["wan"]["mtu"] == 1500)

    evil = json.loads(json.dumps(config))
    evil["lan"]["domain"] = "lan\nserver=6.6.6.6"
    set_draft(ws, evil)
    check("text that would break out of a settings file is refused", ws.of("error") is not None)
    staged(ws)

    config["devices"].append({"mac": TV, "blocked": True, "fixed_ip": "192.168.1.42",
                              "bed_from": "23:00", "bed_to": "07:00"})
    config["devices"] = [d for i, d in enumerate(config["devices"]) if d["mac"] != TV or i == len(config["devices"]) - 1]
    set_draft(ws, config)
    now = staged(ws, lambda s: s["changes"])
    check("a change is described in words, by device name", now and now["changes"] == ["lgwebostv: internet blocked"], now and now["changes"])
    check("the applied settings are untouched", now["applied"]["devices"] != now["draft"]["devices"])

    ws.send({"type": "keep"})
    check("there is nothing to keep before an apply", "nothing waiting" in (ws.of("error") or {}).get("text", ""))
    staged(ws)

    # ---- Apply, and the undo ------------------------------------------------
    ws.send({"type": "apply"})
    applied = staged(ws, lambda s: s["confirm"] is not None)
    check("apply starts the countdown", applied and 0 < applied["confirm"] <= 3 and applied["changes"] == [], applied and applied["confirm"])
    ws.send({"type": "apply"})
    check("a second apply must wait", "still waiting" in (ws.of("error") or {}).get("text", ""))
    staged(ws)
    undone = staged(ws, lambda s: s["confirm"] is None, 8)
    check("without Keep the earlier settings come back", undone and undone["changes"] == ["lgwebostv: internet blocked"], undone)
    event = ws.wait(lambda m: m["type"] == "event" and "Nobody pressed Keep" in m["text"], 3)
    check("and the activity says why", event is not None)

    ws.send({"type": "apply"})
    staged(ws, lambda s: s["confirm"] is not None)
    ws.send({"type": "keep"})
    kept = staged(ws, lambda s: s["confirm"] is None)
    check("keep makes it permanent", kept and kept["changes"] == [] and kept["applied"]["devices"][0]["blocked"], kept)
    quiet = ws.wait(lambda m: m["type"] == "staged" and m["changes"], 4)
    check("and no undo follows", quiet is None, quiet)
    blocked = ws.wait(lambda m: m["type"] == "snapshot" and any(d["mac"] == TV and d["down"] == 0 for d in m["devices"]), 10)
    check("the blocked device's traffic stops", blocked is not None)

    ws.send({"type": "revisions"})
    revisions = ws.of("revisions")
    check("the kept change is an earlier version", revisions and revisions["list"][0]["note"] == "lgwebostv: internet blocked", revisions)

    # ---- The remote server ---------------------------------------------------
    ws.send({"type": "tunnel_link", "link": "trojan://remote-s3cret@198.51.100.9:443?sni=shop.example.net#Oslo"})
    linked = staged(ws, lambda s: s["changes"])
    check("a link fills in the remote server, switched off", linked and linked["draft"]["tunnel"]["host"] == "198.51.100.9"
          and linked["draft"]["tunnel"]["sni"] == "shop.example.net", linked and linked["draft"]["tunnel"])
    ws.send({"type": "tunnel_link", "link": "trojan://x@evil\nserver=6.6.6.6:443"})
    check("a link that would break out of a settings file is refused", ws.of("error") is not None)
    staged(ws)
    ws.of("notice")
    ws.send({"type": "test_tunnel"})
    said = ws.wait(lambda m: m["type"] == "notice" and "Oslo" in m["text"], 12)
    check("the remote server can be tested", said is not None)
    ws.send({"type": "discard"})
    staged(ws, lambda s: not s["changes"])

    # ---- Devices -------------------------------------------------------------
    ws.send({"type": "rename_device", "mac": TV, "name": "Living-room TV"})
    renamed = ws.wait(lambda m: m["type"] == "snapshot" and any(d["name"] == "Living-room TV" and d["named"] for d in m["devices"]), 6)
    check("a device can be named, at once", renamed is not None)
    ws.send({"type": "forget_device", "mac": TV})
    check("an online device cannot be forgotten", "away" in (ws.of("error") or {}).get("text", ""))
    staged(ws)
    ws.send({"type": "wake", "mac": TV})
    check("a wake-up call is acknowledged", "Living-room TV" in (ws.of("notice") or {}).get("text", ""))

    # ---- VPN, files, diagnostics --------------------------------------------
    ws.send({"type": "add_peer", "name": "Tablet"})
    peer = ws.of("peer_added")
    check("adding a VPN device returns its file and a QR code", peer and "[Interface]" in peer["config"]
          and "Endpoint = myhome.example.org:51820" in peer["config"] and "<svg" in peer["qr_svg"], peer and peer["config"])
    draft = staged(ws, lambda s: s["changes"])
    check("the device is in the draft with an address of its own", draft and draft["changes"] == ["VPN device added: Tablet"]
          and draft["draft"]["vpn"]["peers"][-1]["address"] == "10.8.0.4", draft and draft["changes"])
    client_key = peer["config"].split("PrivateKey = ")[1].split("\n")[0]
    check("the device's key is stored nowhere", client_key not in json.dumps(draft))

    for kind, marker in [("nftables", "table inet beacon"), ("dnsmasq", "dhcp-range=set:home"),
                         ("hostapd", "ssid=Home"), ("networkd", "10-beacon-wan.network"), ("wireguard", "PrivateKey=(hidden)")]:
        ws.send({"type": "show_file", "kind": kind, "draft": True})
        shown = ws.of("file")
        check(f"the {kind} file can be read", shown and marker in shown["text"], shown and shown["text"][:80])
    ws.send({"type": "show_file", "kind": "nftables", "draft": True})
    check("the draft's firewall blocks the device", TV in ws.of("file")["text"])
    ws.send({"type": "show_file", "kind": "export", "draft": False})
    export = ws.of("file")
    check("the export is the whole configuration, key included", export and len(json.loads(export["text"])["vpn"]["private_key"]) == 44)

    ws.send({"type": "diagnose", "probe": "ping", "target": "1.1.1.1; reboot"})
    check("a diagnostic target must be a name or an address", ws.of("error") is not None)
    staged(ws)
    ws.send({"type": "diagnose", "probe": "ping", "target": "example.com"})
    done = ws.wait(lambda m: m["type"] == "job" and m["state"] == "done", 10)
    check("a ping runs as a job", done and done["title"] == "Ping example.com", done)

    ws.send({"type": "lookups"})
    lookups = ws.of("lookups")
    check("recent lookups are listed, some blocked", lookups and any(l["blocked"] for l in lookups["list"])
          and any(not l["blocked"] for l in lookups["list"]), lookups and lookups["list"][:3])
    ws.send({"type": "history", "range": "hour"})
    check("history answers", ws.of("history") is not None)

    ws.send({"type": "import", "json": export["text"]})
    back = staged(ws, lambda s: s["changes"] == [])
    check("loading the export makes it the draft", back is not None)
    ws.send({"type": "import", "json": "{not json"})
    check("something that is not settings is refused", "not Beacon settings" in (ws.of("error") or {}).get("text", ""))
    return cookie


def after_restart(port, cookie):
    ws = Socket(port, cookie)
    check("the session survives a restart", ws.status == 101, ws.status)
    now = staged(ws)
    check("kept settings survive a restart", now and any(d["mac"] == TV and d["blocked"] for d in now["applied"]["devices"]))
    snap = ws.wait(lambda m: m["type"] == "snapshot" and any(d["name"] == "Living-room TV" for d in m["devices"]), 8)
    check("device names survive a restart", snap is not None)
    ws.send({"type": "revisions"})
    check("earlier versions survive a restart", len(ws.of("revisions")["list"]) == 1)
    status, _, _ = request(port, "POST", "/api/logout", {}, cookie)
    check("logging out is acknowledged", status == 200, status)
    ws.pending = []
    ws.send({"type": "revisions"})
    answered, closed = False, False
    deadline = time.time() + 8
    while time.time() < deadline and not closed:
        try:
            frame = ws.raw(max(0.05, deadline - time.time()))
        except (ConnectionError, OSError):
            closed = True
            break
        if frame is None:
            break
        if frame[0] == 0x8:
            closed = True
        elif frame[0] == 0x1 and json.loads(frame[1])["type"] == "revisions":
            answered = True
    check("a socket open before the logout runs no more commands and closes", closed and not answered,
          (closed, answered))


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    target = os.environ.get("CARGO_TARGET_DIR", os.path.join(ROOT, "target"))
    parser.add_argument("--beacond", default=os.path.join(target, "debug", "beacond"))
    args = parser.parse_args()
    if not os.path.exists(args.beacond):
        sys.exit(f"check-net-server: {args.beacond} is missing; run cargo build -p beacond")
    if not os.path.exists(os.path.join(ROOT, "web-net", "index.html")):
        sys.exit("check-net-server: web-net/ is missing")

    port = free_port()
    with tempfile.TemporaryDirectory() as tmp:
        command = [args.beacond, "--demo", "--bind", f"127.0.0.1:{port}", "--web", os.path.join(ROOT, "web-net"),
                   "--data", os.path.join(tmp, "data")]
        env = {**os.environ, "BEACON_CONFIRM_SECS": "3"}
        log = open(os.path.join(tmp, "beacond.log"), "w")
        server = subprocess.Popen(command, stderr=log, env=env)
        try:
            answers(port)
            cookie = run(port)
            server.terminate()
            server.wait()
            server = subprocess.Popen(command, stderr=log, env=env)
            answers(port)
            after_restart(port, cookie)
        finally:
            server.terminate()
            server.wait()
            log.close()
            if base.failed:
                print("--- beacond output ---")
                print(open(os.path.join(tmp, "beacond.log")).read()[-3000:])
    print(f"\n{'FAILED' if base.failed else 'all ok'}")
    sys.exit(1 if base.failed else 0)


if __name__ == "__main__":
    main()
