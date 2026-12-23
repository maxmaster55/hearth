#!/usr/bin/env python3
"""Runs beacond for real, as root, on a machine made of namespaces: with
systemd-networkd, nftables and dnsmasq, a provider on one side and a PC on
the other. Applies settings, lets them be undone, keeps them, and starts
beacond again after it was killed.

Usage, from the project root, after `cargo build -p beacond`:

    sudo python3 scripts/check-net-apply.py

Nothing outside the namespaces is touched: the network, /run and the
processes are its own. Needs root, `systemd-networkd`, `dbus-daemon`, `nft`,
`dnsmasq`, `ip`, `unshare` and `nsenter`.
"""
import importlib.util
import os
import shutil
import subprocess
import sys
import tempfile
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TARGET = os.environ.get("CARGO_TARGET_DIR", os.path.join(ROOT, "target"))
BEACOND = os.path.join(TARGET, "debug", "beacond")
NETWORKD = "/usr/lib/systemd/systemd-networkd"


def load(name):
    spec = importlib.util.spec_from_file_location(name.replace("-", "_"), os.path.join(ROOT, "scripts", name + ".py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def run(*args):
    return subprocess.run(args, capture_output=True, text=True)


def until(want, seconds=15.0):
    """What `want()` returns, once it is true or the time is over."""
    deadline = time.time() + seconds
    while True:
        got = want()
        if got or time.time() > deadline:
            return got
        time.sleep(0.2)


def exists(dev):
    return os.path.exists(f"/sys/class/net/{dev}")


def address(dev):
    return run("ip", "-br", "-4", "addr", "show", dev).stdout


def processes(name, needle):
    found = []
    for pid in filter(str.isdigit, os.listdir("/proc")):
        try:
            words = open(f"/proc/{pid}/cmdline", "rb").read().decode().split("\0")
        except OSError:
            continue
        if words[0].endswith(name) and needle in " ".join(words):
            found.append(int(pid))
    return found


def machine():
    """A /run, a bus and a networkd of its own. networkd is told
    it is in a container, so it does not wait for udev."""
    for command in (["mount", "--make-rprivate", "/"], ["mount", "-t", "tmpfs", "-o", "mode=755", "run", "/run"],
                    ["mount", "-t", "sysfs", "-o", "ro", "sys", "/sys"], ["ip", "link", "set", "lo", "up"]):
        done = run(*command)
        if done.returncode:
            sys.exit(f"{' '.join(command)}: {done.stderr.strip()}")
    for folder in ("/run/dbus", "/run/systemd/network", "/run/systemd/system", "/run/systemd/netif/links",
                   "/run/systemd/netif/leases", "/run/systemd/netif/lldp"):
        os.makedirs(folder)
    with open("/run/systemd/container", "w") as mark:
        mark.write("namespaces")
    run("chown", "-R", "systemd-network:systemd-network", "/run/systemd/netif")
    subprocess.run(["dbus-daemon", "--system", "--fork", "--nopidfile"], check=True)
    return subprocess.Popen([NETWORKD], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def main():
    rules, base = load("check-net-rules"), load("check-server")
    check = base.check
    networkd = machine()
    work = tempfile.mkdtemp(prefix="beacon-apply-")
    provider, pc = rules.Ns(), rules.Ns()
    for port, end, ns in (("wan0", "w0", provider), ("lan0", "l0", pc)):
        run("ip", "link", "add", port, "type", "veth", "peer", "name", end)
        run("ip", "link", "set", end, "netns", ns.pid)
        run("ip", "link", "set", port, "up")
        ns.run("ip", "link", "set", "lo", "up")
        ns.run("ip", "link", "set", end, "up")
    provider.run("ip", "addr", "add", "203.0.113.1/24", "dev", "w0")
    provider.run("ip", "route", "add", "192.168.0.0/16", "via", "203.0.113.7")
    dhcp = provider.spawn("dnsmasq", "--keep-in-foreground", "--conf-file=/dev/null", "--port=0", "--interface=w0",
                          "--dhcp-range=203.0.113.7,203.0.113.7,1h", f"--dhcp-leasefile={work}/provider.leases",
                          f"--pid-file={work}/provider.pid", "--user=root")
    server = provider.spawn(sys.executable, "-c", rules.SERVER, "9000")
    server.stdout.readline()

    data, log = os.path.join(work, "data"), open(os.path.join(work, "beacond.log"), "w")
    port = base.free_port()
    ours = os.path.join(data, "run")

    def start():
        proc = subprocess.Popen([BEACOND, "--bind", f"127.0.0.1:{port}", "--web", os.path.join(ROOT, "web-net"), "--data", data],
                                stderr=log, env={**os.environ, "BEACON_CONFIRM_SECS": "12"})
        until(lambda: "open http" in open(log.name).read().rsplit("--- start", 1)[-1])
        return proc

    def staged(want=lambda m: True, timeout=30.0):
        return ws.wait(lambda m: m["type"] == "staged" and want(m), timeout)

    beacond = start()
    try:
        _, _, cookie = base.request(port, "POST", "/api/setup", {"password": base.PASSWORD})
        ws = base.Socket(port, cookie.split(";")[0])
        config = staged()["draft"]
        config["wan"]["iface"], config["lan"]["ifaces"] = "wan0", ["lan0"]
        config["dns"].update(upstream=["203.0.113.1"], block_ads=False, block_adult=False)
        ws.send({"type": "set_draft", "config": config})
        staged(lambda m: m["changes"])
        ws.send({"type": "apply"})
        waiting = staged(lambda m: m["confirm"] is not None)
        check("settings are applied and wait for Keep", waiting is not None, list(ws.pending)[-1:] if not waiting else "")
        check("the home network has the router's address", until(lambda: "192.168.1.1/24" in address("br-lan")), address("br-lan"))
        check("the internet side got its address", until(lambda: "203.0.113.7" in address("wan0")), address("wan0"))
        pc.run("ip", "addr", "add", "192.168.1.10/24", "dev", "l0")
        pc.run("ip", "route", "add", "default", "via", "192.168.1.1")
        check("a home device reaches the internet", until(lambda: rules.connect(pc, "203.0.113.1", 9000)) == "203.0.113.7")
        check("dnsmasq runs", len(processes("dnsmasq", ours)) == 1)

        # Nobody presses Keep.
        undone = staged(lambda m: m["confirm"] is None and not m["applied"]["wan"]["iface"], 40)
        check("without Keep the settings are taken back", undone is not None)
        check("the bridge, the firewall and dnsmasq are gone again", until(lambda: not exists("br-lan")
              and run("nft", "list", "table", "inet", "beacon").returncode != 0 and not processes("dnsmasq", ours)))
        check("the home port is free again", until(lambda: "master" not in run("ip", "link", "show", "lan0").stdout),
              run("ip", "link", "show", "lan0").stdout)

        ws.send({"type": "apply"})
        staged(lambda m: m["confirm"] is not None)
        ws.send({"type": "keep"})
        kept = staged(lambda m: m["confirm"] is None and m["applied"]["wan"]["iface"] == "wan0")
        check("the same settings can be applied again and kept", kept is not None
              and until(lambda: rules.connect(pc, "203.0.113.1", 9000)) == "203.0.113.7")
        seen = ws.wait(lambda m: m["type"] == "snapshot" and any(d["ip"] == "192.168.1.10" and d["online"] for d in m["devices"]), 15)
        check("the home device is listed", seen is not None)

        # Another address for the house: what was made before takes it up.
        config = kept["draft"]
        config["lan"]["address"] = "192.168.2.1"
        config["dhcp"].update(start="192.168.2.100", end="192.168.2.200")
        ws.send({"type": "set_draft", "config": config})
        staged(lambda m: m["changes"])
        ws.send({"type": "apply"})
        staged(lambda m: m["confirm"] is not None)
        moved = until(lambda: "192.168.2.1/24" in address("br-lan") and "192.168.1.1/" not in address("br-lan"))
        check("a new router address replaces the old one", moved, address("br-lan"))
        ws.send({"type": "revert"})
        staged(lambda m: m["confirm"] is None)
        check("going back restores the old one", until(lambda: "192.168.1.1/24" in address("br-lan")
              and "192.168.2.1/" not in address("br-lan")), address("br-lan"))

        before = processes("dnsmasq", ours)
        os.kill(before[0], 9)
        check("a dnsmasq that died is started again", until(lambda: processes("dnsmasq", ours) not in ([], before)))

        # Killed, as when the machine runs out of memory: dnsmasq lives on.
        before = processes("dnsmasq", ours)
        beacond.kill()
        beacond.wait()
        check("dnsmasq outlives a beacond that is killed (so this tests something)", processes("dnsmasq", ours) == before)
        run("ip", "link", "delete", "br-lan")
        log.write("--- start\n")
        log.flush()
        beacond = start()
        after = until(lambda: (lambda p: p if len(p) == 1 and p != before else None)(processes("dnsmasq", ours)))
        time.sleep(3)
        check("the next beacond replaces it with its own", after and processes("dnsmasq", ours) == after, (before, after))
        check("and routes with the kept settings", until(lambda: rules.connect(pc, "203.0.113.1", 9000)) == "203.0.113.7")

        # A start while networkd cannot help: tried again, and an alert.
        beacond.kill()
        beacond.wait()
        run("ip", "link", "delete", "br-lan")
        networkd.terminate()
        networkd.wait()
        log.write("--- start\n")
        log.flush()
        beacond = start()
        ws = base.Socket(port, cookie.split(";")[0])
        alert = ws.wait(lambda m: m["type"] == "snapshot" and any(a["key"] == "apply" for a in m["alerts"]), 30)
        check("settings that cannot be put on are an alert", alert is not None)
        networkd = subprocess.Popen([NETWORKD], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        gone = ws.wait(lambda m: m["type"] == "snapshot" and not any(a["key"] == "apply" for a in m["alerts"]), 60)
        check("and are put on once that works", gone is not None and until(lambda: "192.168.1.1/24" in address("br-lan")))
    finally:
        for proc in (beacond, networkd, dhcp, server, provider.proc, pc.proc):
            proc.kill()
        if base.failed:
            print("--- beacond output ---")
            print(open(log.name).read()[-3000:])
        shutil.rmtree(work, ignore_errors=True)
    print(f"\n{'FAILED' if base.failed else 'all ok'}")
    sys.exit(1 if base.failed else 0)


if __name__ == "__main__":
    if os.geteuid() != 0:
        sys.exit("check-net-apply: run it as root; it works in namespaces of its own")
    missing = [t for t in ("nft", "dnsmasq", "ip", "unshare", "nsenter", "dbus-daemon", "networkctl") if not shutil.which(t)]
    if missing or not os.path.exists(NETWORKD):
        sys.exit(f"check-net-apply: not installed: {', '.join(missing) or 'systemd-networkd'}")
    if not os.path.exists(BEACOND):
        sys.exit(f"{BEACOND} is missing; run cargo build -p beacond")
    if os.environ.get("BEACON_IN_NS") != "1":
        os.environ["BEACON_IN_NS"] = "1"
        os.execvp("unshare", ["unshare", "--net", "--mount", "--pid", "--fork", "--kill-child", "--mount-proc",
                              sys.executable, os.path.abspath(__file__)])
    main()
