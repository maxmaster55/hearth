#!/usr/bin/env python3
"""Loads Beacon's generated firewall and DNS settings into a real kernel and
real dnsmasq, and sends traffic through them.

It builds a tiny network out of namespaces: a "provider" on one side of the
router, a PC and a camera on the home side. Nothing outside the namespaces
is touched, and no root is needed: the script re-runs itself with
`unshare -rn`, where it is root over a network of its own.

Needs `nft`, `dnsmasq`, `ip`, `unshare` and `nsenter`. Set NFT or DNSMASQ to
use a program that is not on PATH.
"""
import json, os, shutil, socket, struct, subprocess, sys, tempfile, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TARGET = os.environ.get("CARGO_TARGET_DIR", os.path.join(ROOT, "target"))
BEACOND = os.path.join(TARGET, "debug", "beacond")
NFT = os.environ.get("NFT") or shutil.which("nft")
DNSMASQ = os.environ.get("DNSMASQ") or shutil.which("dnsmasq")

CAMERA_MAC = "02:00:00:00:00:80"
KEY = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="

SETTINGS = {
    "wan": {"iface": "enp1s0"},
    "lan": {"ifaces": ["enp2s0"]},
    "dns": {"upstream": ["203.0.113.1"], "deny": ["ads.example"], "allow": ["fine.ads.example"],
            "records": [{"name": "nas.lan", "ip": "192.168.1.10"}]},
    "firewall": {
        "forwards": [{"id": 1, "name": "Jellyfin", "proto": "tcp", "port": 8096,
                      "to": "192.168.1.10", "to_port": 9000, "enabled": True}],
        "rules": [{"id": 2, "name": "No telnet out", "action": "reject", "from": "home",
                   "to": "internet", "proto": "tcp", "port": 23, "enabled": True}],
    },
    "vpn": {"enabled": True, "private_key": KEY, "public_key": KEY,
            "peers": [{"id": 3, "name": "Phone", "public_key": KEY, "address": "10.8.0.2", "enabled": True}]},
    "wifi": {"enabled": True, "iface": "wlan0", "password": "correct horse", "country": "DE",
             "guest": {"enabled": True, "password": "guests only"}},
    "devices": [
        {"mac": CAMERA_MAC, "blocked": True, "bed_from": "23:00", "bed_to": "07:00"},
        {"mac": "02:00:00:00:00:10", "fixed_ip": "192.168.1.10", "limit_mbit": 50,
         "bed_from": "23:00", "bed_to": "07:00"},
    ],
}

results = []


def check(name, ok, detail=""):
    results.append(ok)
    print(("ok   " if ok else "FAIL ") + name + (f"  [{detail}]" if detail and not ok else ""))


def sh(*args, check_=True):
    done = subprocess.run(args, capture_output=True, text=True)
    if check_ and done.returncode != 0:
        sys.exit(f"{' '.join(args)}: {done.stderr.strip()}")
    return done


class Ns:
    """A network namespace kept alive by a sleeping process."""

    def __init__(self):
        self.proc = subprocess.Popen(["unshare", "-n", "sleep", "600"])
        time.sleep(0.2)
        self.pid = str(self.proc.pid)

    def run(self, *args, **kw):
        return subprocess.run(["nsenter", f"--net=/proc/{self.pid}/ns/net", *args],
                              capture_output=True, text=True, **kw)

    def spawn(self, *args):
        return subprocess.Popen(["nsenter", f"--net=/proc/{self.pid}/ns/net", *args],
                                stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)

    def py(self, code, timeout=6):
        try:
            return self.run(sys.executable, "-c", code, timeout=timeout)
        except subprocess.TimeoutExpired:
            return subprocess.CompletedProcess([], 124, "", "timeout")


SERVER = """
import socket,sys
s=socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind(("0.0.0.0", int(sys.argv[1]))); s.listen(8)
print("ready", flush=True)
while True:
    c,a=s.accept(); c.sendall(a[0].encode()); c.close()
"""
CONNECT = """
import socket
s=socket.create_connection(("{host}", {port}), timeout=2)
print(s.recv(100).decode())
"""


def connect(ns, host, port):
    """What the server says the caller's address was, or None."""
    done = ns.py(CONNECT.format(host=host, port=port))
    return done.stdout.strip() if done.returncode == 0 else None


def dns(server, name):
    """Asks `server` for `name`'s address. Returns it, or a reply-code word."""
    query = struct.pack(">HHHHHH", 0x1234, 0x0100, 1, 0, 0, 0)
    query += b"".join(bytes([len(p)]) + p.encode() for p in name.split(".")) + b"\0"
    query += struct.pack(">HH", 1, 1)
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.settimeout(3)
    s.sendto(query, (server, 53))
    try:
        reply = s.recv(512)
    except socket.timeout:
        return "timeout"
    code = reply[3] & 0x0F
    answers = struct.unpack(">H", reply[6:8])[0]
    if code:
        return f"code {code}"
    if not answers:
        return "empty"
    return socket.inet_ntoa(reply[-4:])


def main():
    work = tempfile.mkdtemp(prefix="beacon-rules-")
    settings = os.path.join(work, "settings.json")
    json.dump(SETTINGS, open(settings, "w"))
    out, data = os.path.join(work, "out"), os.path.join(work, "data")
    done = sh(BEACOND, "--data", data, "--render", out, "--config", settings)
    run = os.path.join(data, "run")
    open(os.path.join(run, "blocklist.conf"), "w").close()

    # The network: provider -- enp1s0 [router] br-lan -- pc, camera.
    provider, pc, camera, guest = Ns(), Ns(), Ns(), Ns()
    sh("ip", "link", "add", "enp1s0", "type", "veth", "peer", "name", "w0")
    sh("ip", "link", "set", "w0", "netns", provider.pid)
    sh("ip", "addr", "add", "203.0.113.7/24", "dev", "enp1s0")
    sh("ip", "link", "add", "br-lan", "type", "bridge")
    sh("ip", "addr", "add", "192.168.1.1/24", "dev", "br-lan")
    sh("ip", "link", "add", "br-guest", "type", "bridge")
    sh("ip", "addr", "add", "192.168.9.1/24", "dev", "br-guest")
    sh("ip", "link", "add", "wg0", "type", "bridge")
    sh("ip", "addr", "add", "10.8.0.1/24", "dev", "wg0")
    for name, ns, ip, mac in [("p", pc, "192.168.1.10", "02:00:00:00:00:10"), ("c", camera, "192.168.1.80", CAMERA_MAC)]:
        sh("ip", "link", "add", f"{name}0", "type", "veth", "peer", "name", f"{name}1")
        sh("ip", "link", "set", f"{name}1", "netns", ns.pid)
        sh("ip", "link", "set", f"{name}0", "master", "br-lan", "up")
        for cmd in [["ip", "link", "set", f"{name}1", "address", mac], ["ip", "link", "set", "lo", "up"],
                    ["ip", "addr", "add", f"{ip}/24", "dev", f"{name}1"], ["ip", "link", "set", f"{name}1", "up"],
                    ["ip", "route", "add", "default", "via", "192.168.1.1"]]:
            ns.run(*cmd)
    sh("ip", "link", "add", "g0", "type", "veth", "peer", "name", "g1")
    sh("ip", "link", "set", "g1", "netns", guest.pid)
    sh("ip", "link", "set", "g0", "master", "br-guest", "up")
    for cmd in [["ip", "addr", "add", "192.168.9.100/24", "dev", "g1"], ["ip", "link", "set", "g1", "up"],
                ["ip", "route", "add", "default", "via", "192.168.9.1"]]:
        guest.run(*cmd)
    for cmd in [["ip", "link", "set", "lo", "up"], ["ip", "addr", "add", "203.0.113.1/24", "dev", "w0"],
                ["ip", "link", "set", "w0", "up"],
                # A provider that knows the way to the home network: without
                # the firewall it could reach in.
                ["ip", "route", "add", "192.168.1.0/24", "via", "203.0.113.7"]]:
        provider.run(*cmd)
    for dev in ["lo", "enp1s0", "br-lan", "br-guest", "wg0"]:
        sh("ip", "link", "set", dev, "up")
    open("/proc/sys/net/ipv4/ip_forward", "w").write("1")

    servers = [provider.spawn(sys.executable, "-c", SERVER, "9000"), provider.spawn(sys.executable, "-c", SERVER, "23"),
               pc.spawn(sys.executable, "-c", SERVER, "9000"), pc.spawn(sys.executable, "-c", SERVER, "22")]
    for server in servers:
        server.stdout.readline()

    # Before the rules: the provider can reach into the home network.
    check("without rules, the provider reaches a home device (so the test network works)",
          connect(provider, "192.168.1.10", 22) == "203.0.113.1")

    rules = os.path.join(out, "beacon.nft")
    done = sh(NFT, "-c", "-f", rules, check_=False)
    check("nft accepts the generated rules", done.returncode == 0, done.stderr.strip()[:300])
    sh(NFT, "-f", rules)
    done = sh(NFT, "-f", rules, check_=False)
    check("loading them a second time replaces them cleanly", done.returncode == 0, done.stderr.strip()[:300])

    seen = connect(pc, "203.0.113.1", 9000)
    check("a home device reaches the internet, and appears as the router", seen == "203.0.113.7", str(seen))
    check("the provider can no longer reach into the home network", connect(provider, "192.168.1.10", 22) is None)
    seen = connect(provider, "203.0.113.7", 8096)
    check("a forwarded port reaches the device behind it", seen == "203.0.113.1", str(seen))
    check("a port that is not forwarded is closed", connect(provider, "203.0.113.7", 22) is None)
    ping = provider.run("ping", "-n", "-c", "1", "-W", "1", "203.0.113.7")
    check("the router does not answer pings from the internet", ping.returncode != 0)
    ping = pc.run("ping", "-n", "-c", "1", "-W", "1", "203.0.113.1")
    check("a home device can ping the internet", ping.returncode == 0, ping.stdout[-200:])
    check("a blocked device cannot reach the internet", connect(camera, "203.0.113.1", 9000) is None)
    check("a blocked device still reaches the home network", connect(camera, "192.168.1.10", 9000) == "192.168.1.80")
    check("the person's own rule is enforced", connect(pc, "203.0.113.1", 23) is None)

    # Guests: the internet, and nothing of the house. A port Docker publishes
    # is redirected like this one, before Beacon's rules see it.
    check("a guest reaches the internet", connect(guest, "203.0.113.1", 9000) == "203.0.113.7")
    check("a guest does not reach a home device", connect(guest, "192.168.1.10", 9000) is None)
    published = os.path.join(work, "published.nft")
    open(published, "w").write("table ip dockerlike {\n\tchain prerouting {\n\t\ttype nat hook prerouting priority dstnat;\n"
                               "\t\ttcp dport 8080 dnat to 192.168.1.10:9000\n\t}\n}\n")
    sh(NFT, "-f", published)
    check("a port Docker publishes stays reachable from the internet", connect(provider, "203.0.113.7", 8080) == "203.0.113.1")
    check("but not for guests", connect(guest, "192.168.9.1", 8080) is None)

    # Bedtime: the set Beacon fills by the clock.
    asleep = os.path.join(work, "asleep.nft")
    open(asleep, "w").write("flush set inet beacon asleep\nadd element inet beacon asleep { 02:00:00:00:00:10 }\n")
    sh(NFT, "-f", asleep)
    check("a device in its bedtime is cut off", connect(pc, "203.0.113.1", 9000) is None)
    open(asleep, "w").write("flush set inet beacon asleep\n")
    sh(NFT, "-f", asleep)
    check("and is back when it ends", connect(pc, "203.0.113.1", 9000) == "203.0.113.7")

    # The counters Beacon reads, parsed the way beacond parses them.
    def elements(name):
        root = json.loads(sh(NFT, "-j", "list", "set", "inet", "beacon", name).stdout)
        return {e["elem"]["val"]: e["elem"]["counter"]["bytes"]
                for item in root["nftables"] for e in item.get("set", {}).get("elem", [])}
    down, up = elements("acct_down"), elements("acct_up")
    check("downloads are counted per device", down.get("192.168.1.10", 0) > 0, str(down))
    check("uploads are counted per device", up.get("192.168.1.10", 0) > 0, str(up))
    root = json.loads(sh(NFT, "-j", "list", "counter", "inet", "beacon", "wan_dropped").stdout)
    dropped = next(item["counter"]["packets"] for item in root["nftables"] if "counter" in item)
    check("what the firewall drops is counted", dropped > 0, str(dropped))

    # Docker's forwarding policy.
    sh(NFT, "add", "table", "ip", "filter")
    sh(NFT, "add", "chain", "ip", "filter", "DOCKER-USER")
    done = sh(NFT, "-f", os.path.join(out, "docker.nft"), check_=False)
    check("the Docker companion rules load, twice",
          done.returncode == 0 and sh(NFT, "-f", os.path.join(out, "docker.nft"), check_=False).returncode == 0,
          done.stderr.strip()[:300])

    # DNS and the lease settings, in a real dnsmasq.
    conf = os.path.join(out, "dnsmasq.conf")
    done = sh(DNSMASQ, "--test", f"--conf-file={conf}", check_=False)
    check("dnsmasq accepts the generated settings", done.returncode == 0, done.stderr.strip()[:300])
    # --no-daemon, where beacond uses --keep-in-foreground: it skips the
    # change of user, which a namespace like this one does not allow.
    daemon = subprocess.Popen([DNSMASQ, "--no-daemon", f"--conf-file={conf}",
                               f"--pid-file={os.path.join(run, 'dnsmasq.pid')}"], stderr=subprocess.PIPE, text=True)
    time.sleep(1.0)
    alive = daemon.poll() is None
    check("dnsmasq starts and stays up", alive, "" if alive else daemon.stderr.read()[-400:])
    if alive:
        check("the router's own name resolves", dns("192.168.1.1", "router.lan") == "192.168.1.1", dns("192.168.1.1", "router.lan"))
        check("a local name resolves", dns("192.168.1.1", "nas.lan") == "192.168.1.10")
        answer = dns("192.168.1.1", "ads.example")
        check("a blocked name goes nowhere", answer == "0.0.0.0", answer)
        answer = dns("192.168.1.1", "fine.ads.example")
        check("a name allowed under a blocked one is asked for", answer != "0.0.0.0", answer)
        time.sleep(0.3)
        log = open(os.path.join(run, "dns.log")).read()
        check("lookups are logged in the form Beacon reads",
              "query[A] ads.example from 192.168.1.1" in log and "config ads.example is 0.0.0.0" in log, log[-400:])
        daemon.terminate()

    for server in servers:
        server.kill()
    for ns in (provider, pc, camera, guest):
        ns.proc.kill()
    shutil.rmtree(work, ignore_errors=True)
    failed = results.count(False)
    print(f"\n{len(results) - failed} ok, {failed} fail")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    for tool, what in [(NFT, "nft"), (DNSMASQ, "dnsmasq")]:
        if not tool:
            sys.exit(f"{what} is not installed (or set {what.upper()} to its path).")
    if not os.path.exists(BEACOND):
        sys.exit(f"{BEACOND} is missing; run cargo build -p beacond")
    if os.environ.get("BEACON_IN_NS") != "1":
        os.execvpe("unshare", ["unshare", "-rn", sys.executable, os.path.abspath(__file__)],
                   {**os.environ, "BEACON_IN_NS": "1", "NFT": NFT, "DNSMASQ": DNSMASQ})
    main()
