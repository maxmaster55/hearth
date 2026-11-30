#!/usr/bin/env python3
"""Loads the data-use table Hearth's helper writes into a real kernel and
sends traffic through it.

It builds a small copy of a home server out of namespaces: the server, which
is also the home router, with the modem and a PC on its home network and
three apps' containers on two Docker-like bridges. The modem stands in for
the internet. Nothing outside the namespaces is touched, and no root is
needed: the script re-runs itself with `unshare -rn`, where it is root over
a network of its own.

The table is `crates/kit/tests/fixtures/traffic.nft`, the text kit's renderer
must produce for its sample (its unit test says so). `--record` also writes
what `nft -j reset counters` printed to the fixture kit parses.

Needs `nft`, `ip`, `unshare` and `nsenter`. Set NFT to use an nft that is not
on PATH.
"""
import json, os, shutil, subprocess, sys, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
FIXTURES = os.path.join(ROOT, "crates", "kit", "tests", "fixtures")
RULES = os.path.join(FIXTURES, "traffic.nft")
RESET = os.path.join(FIXTURES, "traffic-reset.json")
NFT = os.environ.get("NFT") or shutil.which("nft")
TABLE = "hearth_traffic"
EMPTY = f"table inet {TABLE}\ndelete table inet {TABLE}\n"

# The fixture's apps, as it limits them.
INTERNET, INTERNET6 = "203.0.113.1", "2001:db8:ff::1"
JELLYFIN_UP, JELLYFIN_DOWN = 1_000 * 125, 10_000 * 125  # bytes/second

results = []


def check(name, ok, detail=""):
    results.append(ok)
    print(("ok   " if ok else "FAIL ") + name + (f"  [{detail}]" if detail and not ok else ""))


def sh(*args, check_=True, stdin=None):
    done = subprocess.run(args, capture_output=True, text=True, input=stdin)
    if check_ and done.returncode != 0:
        sys.exit(f"{' '.join(args)}: {done.stderr.strip()}")
    return done


def nft(text):
    """Loads `text` the way the helper does, on standard input."""
    return sh(NFT, "-f", "-", stdin=text, check_=False)


def reset():
    """The counters, read and zeroed, as the helper reads them: {name: bytes},
    or None when there is no table."""
    done = sh(NFT, "-j", "reset", "counters", "table", "inet", TABLE, check_=False)
    if done.returncode != 0:
        return None
    root = json.loads(done.stdout)
    return {item["counter"]["name"]: item["counter"]["bytes"] for item in root["nftables"] if "counter" in item}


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

    def py(self, code, *args, timeout=15):
        try:
            done = self.run(sys.executable, "-c", code, *map(str, args), timeout=timeout)
        except subprocess.TimeoutExpired:
            return None
        return done.stdout.strip() if done.returncode == 0 else None


# A server that, for each connection, reads one line "send <bytes> <secs>",
# sends that many bytes back for at most that long, and meanwhile reads
# whatever the caller sends until it is done.
PEER = """
import socket, sys, threading, time
family = socket.AF_INET6 if ":" in sys.argv[1] else socket.AF_INET
s = socket.socket(family); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind((sys.argv[1], 9000)); s.listen(8)
print("ready", flush=True)
def push(c, size, secs):
    end, sent, chunk = time.time() + secs, 0, b"x" * 65536
    try:
        while sent < size and time.time() < end:
            sent += c.send(chunk[: size - sent])
        c.shutdown(socket.SHUT_WR)
    except OSError:
        pass
def serve(c):
    f = c.makefile("rb")
    line = f.readline().split()
    if not line:  # only checking that it is there
        c.close()
        return
    _, size, secs = line
    threading.Thread(target=push, args=(c, int(size), float(secs))).start()
    try:
        while f.read1(65536):
            pass
    except OSError:
        pass
while True:
    c, _ = s.accept()
    threading.Thread(target=serve, args=(c,)).start()
"""

# Connects to the peer, asks for `down` bytes, sends `up` bytes, both for at
# most `secs` seconds, and prints how many bytes per second came in during
# seconds 1 to 4 and how many came in all told.
TALK = """
import socket, sys, threading, time
host, up, down, secs = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), float(sys.argv[4])
c = socket.create_connection((host, 9000), timeout=3)
c.settimeout(secs + 5)
c.sendall(f"send {down} {secs}\\n".encode())
def push():
    end, sent, chunk = time.time() + secs, 0, b"x" * 65536
    try:
        while sent < up and time.time() < end:
            sent += c.send(chunk[: up - sent])
    finally:
        c.shutdown(socket.SHUT_WR)
threading.Thread(target=push).start()
start, window, total = None, 0, 0
while True:
    data = c.recv(65536)
    if not data:
        break
    now = time.time()
    start = start or now
    total += len(data)
    window += len(data) if 1 <= now - start < 4 else 0
print(window // 3, total)
"""

# Sends for `secs` seconds and prints the bytes per second that got through,
# measured by the bytes the peer acknowledged: the send buffer is kept small
# so what was handed over is close to what arrived.
UPLOAD = """
import socket, sys, time
host, secs = sys.argv[1], float(sys.argv[2])
c = socket.socket(socket.AF_INET6 if ":" in host else socket.AF_INET)
c.setsockopt(socket.SOL_SOCKET, socket.SO_SNDBUF, 65536)
c.settimeout(3)
c.connect((host, 9000))
c.sendall(f"send 0 {secs}\\n".encode())
c.settimeout(0.2)
start, chunk, sent, mark = time.time(), b"x" * 65536, 0, None
while time.time() - start < secs:
    try:
        sent += c.send(chunk)
    except socket.timeout:
        pass
    if mark is None and time.time() - start >= 1:
        mark = (time.time(), sent)
print(int((sent - mark[1]) / (time.time() - mark[0])))
"""

# Whether a connection opens, from the address given second if any.
CONNECT = """
import socket, sys
source = (sys.argv[2], 0) if len(sys.argv) > 2 else None
try:
    socket.create_connection((sys.argv[1], 9000), timeout=2, source_address=source).close()
    print("yes")
except OSError:
    print("no")
"""


def reaches(ns, host, source=None):
    return ns.py(CONNECT, host, *([source] if source else [])) == "yes"


def main():
    record = "--record" in sys.argv
    rules = open(RULES).read()

    # The server is this namespace. Its home network, br-lan, has the modem
    # (the way out, and the internet behind it) and a PC; each Docker-like
    # bridge has containers.
    modem, pc, jellyfin, nextcloud, myapp = Ns(), Ns(), Ns(), Ns(), Ns()
    for cmd in [["link", "add", "br-lan", "type", "bridge"],
                ["addr", "add", "10.10.10.2/24", "dev", "br-lan"],
                ["addr", "add", "2001:db8:1::2/64", "dev", "br-lan", "nodad"],
                ["link", "add", "br-a", "type", "bridge"],
                ["addr", "add", "172.18.0.1/16", "dev", "br-a"],
                ["addr", "add", "2001:db8:18::1/64", "dev", "br-a", "nodad"],
                ["link", "add", "br-b", "type", "bridge"],
                ["addr", "add", "172.19.0.1/16", "dev", "br-b"]]:
        sh("ip", *cmd)
    plugs = [("m", modem, "br-lan", "10.10.10.1/24", "2001:db8:1::1/64", None, None),
             ("p", pc, "br-lan", "10.10.10.20/24", None, "10.10.10.2", None),
             ("j", jellyfin, "br-a", "172.18.0.2/16", "2001:db8:18::2/64", "172.18.0.1", "2001:db8:18::1"),
             ("n", nextcloud, "br-a", "172.18.0.3/16", None, "172.18.0.1", None),
             ("x", myapp, "br-b", "172.19.0.3/16", None, "172.19.0.1", None)]
    for name, ns, bridge, ip4, ip6, gw4, gw6 in plugs:
        sh("ip", "link", "add", f"{name}0", "type", "veth", "peer", "name", f"{name}1")
        sh("ip", "link", "set", f"{name}1", "netns", ns.pid)
        sh("ip", "link", "set", f"{name}0", "master", bridge, "up")
        cmds = [["link", "set", "lo", "up"], ["addr", "add", ip4, "dev", f"{name}1"],
                ["link", "set", f"{name}1", "up"]]
        if ip6:
            cmds.append(["addr", "add", ip6, "dev", f"{name}1", "nodad"])
        if gw4:
            cmds.append(["route", "add", "default", "via", gw4])
        if gw6:
            cmds.append(["-6", "route", "add", "default", "via", gw6])
        for cmd in cmds:
            ns.run("ip", *cmd)
    # The internet, as far as anyone here knows, is behind the modem; it
    # routes the containers' networks back through the server.
    for cmd in [["addr", "add", f"{INTERNET}/32", "dev", "lo"],
                ["addr", "add", f"{INTERNET6}/128", "dev", "lo"],
                ["route", "add", "172.16.0.0/12", "via", "10.10.10.2"],
                ["-6", "route", "add", "2001:db8:18::/64", "via", "2001:db8:1::2"]]:
        modem.run("ip", *cmd)
    for dev in ["lo", "br-lan", "br-a", "br-b"]:
        sh("ip", "link", "set", dev, "up")
    sh("ip", "route", "add", "default", "via", "10.10.10.1")
    sh("ip", "-6", "route", "add", "default", "via", "2001:db8:1::1")
    open("/proc/sys/net/ipv4/ip_forward", "w").write("1")
    open("/proc/sys/net/ipv6/conf/all/forwarding", "w").write("1")
    offload = sh("ethtool", "-k", "j1", check_=False).stdout if shutil.which("ethtool") else ""

    peers = [ns.spawn(sys.executable, "-c", PEER, addr)
             for ns, addr in [(modem, INTERNET), (modem, INTERNET6), (pc, "10.10.10.20"),
                              (jellyfin, "172.18.0.2"), (myapp, "172.19.0.3")]]
    peers += [subprocess.Popen([sys.executable, "-c", PEER, addr], stdout=subprocess.PIPE, text=True)
              for addr in ("172.18.0.1", "172.19.0.1")]
    for peer in peers:
        peer.stdout.readline()
    # The first IPv6 packets wait on neighbour discovery for a second or two.
    jellyfin.run("ping", "-6", "-c", "1", "-W", "5", INTERNET6)
    check("without the table, every app reaches the internet (so the test network works)",
          all(reaches(ns, INTERNET) for ns in (jellyfin, nextcloud, myapp)) and reaches(jellyfin, INTERNET6))

    done = sh(NFT, "-c", "-f", RULES, check_=False)
    check("nft accepts the rendered table", done.returncode == 0, done.stderr.strip()[:400])
    done = nft(rules)
    check("it loads", done.returncode == 0, done.stderr.strip()[:400])
    done = nft(rules)
    check("loading it a second time replaces it cleanly", done.returncode == 0, done.stderr.strip()[:400])
    hooks = sh(NFT, "list", "table", "inet", TABLE).stdout
    check("it hooks forward and nothing else",
          "hook forward" in hooks and not any(f"hook {h}" in hooks for h in ("input", "output", "prerouting", "postrouting")),
          hooks)
    for odd in ["a.", "a-", "a..b", "9", "x-1.2", "A_b.C-d", "a" * 128]:
        done = sh(NFT, "-c", "-f", "-", stdin=rules.replace("My.app-1_x", odd), check_=False)
        check(f"an app called {odd[:20]!r} is a valid name for its chains and counters", done.returncode == 0,
              done.stderr.strip()[:300])

    # Counting.
    reset()
    talk = nextcloud.py(TALK, INTERNET, 300_000, 500_000, 3)
    counts = reset() or {}
    check("an app's talk with the internet reached the far end", talk is not None and talk.split()[1] == "500000", str(talk))
    check("what an app sends to the internet is counted as up",
          300_000 <= counts.get("up_nextcloud", 0) < 400_000, str(counts))
    check("what it receives from the internet is counted as down",
          500_000 <= counts.get("dn_nextcloud", 0) < 600_000, str(counts))
    check("reading the counters zeroes them", (reset() or {}).get("dn_nextcloud") == 0)
    nextcloud.py(TALK, "10.10.10.20", 200_000, 200_000, 3)
    nextcloud.py(TALK, "172.18.0.2", 200_000, 200_000, 3)
    check("an app reaches the server", reaches(nextcloud, "172.18.0.1"))
    jellyfin.py(TALK, "10.10.10.20", 200_000, 200_000, 3)
    counts = reset() or {}
    check("talk with the home network, the server and other apps is not counted",
          sum(counts.values()) == 0, str(counts))
    jellyfin.py(TALK, INTERNET6, 100_000, 100_000, 3)
    counts = reset() or {}
    check("IPv6 talk with the internet is counted",
          counts.get("up_jellyfin", 0) >= 100_000 and counts.get("dn_jellyfin", 0) >= 100_000, str(counts))

    # Only what the firewall let through is counted: a chain at the usual
    # priority (Docker's, a router's) drops first.
    nft("table ip gate {\n\tchain forward {\n\t\ttype filter hook forward priority 0; policy accept;\n"
        f"\t\tip daddr {INTERNET} tcp dport 9000 drop\n\t}}\n}}\n")
    nextcloud.py(CONNECT, INTERNET)
    counts = reset() or {}
    check("what another firewall drops first is not counted", counts.get("up_nextcloud") == 0, str(counts))
    nft("delete table ip gate\n")

    # The block, and what a blocked app may still do.
    myapp.py(TALK, INTERNET, 100_000, 100_000, 2)
    check("a blocked app cannot reach the internet", not reaches(myapp, INTERNET))
    check("a blocked app still reaches the home network", reaches(myapp, "10.10.10.20"))
    check("a blocked app still reaches the server", reaches(myapp, "172.19.0.1"))
    check("the internet cannot reach a blocked app", not reaches(modem, "172.19.0.3", INTERNET))
    check("the home network still reaches a blocked app", reaches(pc, "172.19.0.3"))
    for ns, host in [(jellyfin, INTERNET), (nextcloud, INTERNET), (jellyfin, INTERNET6)]:
        ns.py(TALK, host, 20_000, 20_000, 2)
    counts = reset() or {}
    if record:
        sh(NFT, "-j", "reset", "counters", "table", "inet", TABLE)  # zero, for the shape below
    check("a blocked app's sending is not counted (it never left)", counts.get("up_My.app-1_x") == 0, str(counts))
    check("what reached a blocked app is counted (it came in)", counts.get("dn_My.app-1_x", 0) > 0, str(counts))

    # The speed limits, with segmentation offload on as it is by default.
    check("veth has segmentation offload on, so the limits meet 64 KiB packets",
          "generic-segmentation-offload: on" in offload or not offload, offload[:200])
    up = jellyfin.py(UPLOAD, INTERNET, 6, timeout=20)
    up = int(up) if up else 0
    check(f"a limited upload holds near its limit ({up} of {JELLYFIN_UP} bytes/s)",
          0.6 * JELLYFIN_UP <= up <= 1.2 * JELLYFIN_UP)
    down = jellyfin.py(TALK, INTERNET, 0, 50_000_000, 6, timeout=20)
    down = int(down.split()[0]) if down else 0
    check(f"a limited download holds near its limit ({down} of {JELLYFIN_DOWN} bytes/s)",
          0.6 * JELLYFIN_DOWN <= down <= 1.2 * JELLYFIN_DOWN)
    free = nextcloud.py(TALK, INTERNET, 0, 10**12, 6, timeout=20)
    free = int(free.split()[0]) if free else 0
    check(f"an app without a limit is not held back ({free} bytes/s)", free > 4 * JELLYFIN_DOWN)

    # The shape of what nft prints, which kit parses.
    live = json.loads(sh(NFT, "-j", "reset", "counters", "table", "inet", TABLE).stdout)
    if record:
        nft(rules)
        for ns, host in [(jellyfin, INTERNET), (nextcloud, INTERNET)]:
            ns.py(TALK, host, 20_000, 20_000, 2)
        reaches(modem, "172.19.0.3", INTERNET)
        live = json.loads(sh(NFT, "-j", "reset", "counters", "table", "inet", TABLE).stdout)
        with open(RESET, "w") as out:
            json.dump(live, out)
            out.write("\n")
        print(f"wrote {RESET}")
    recorded = json.load(open(RESET))
    shape = lambda root: sorted((item["counter"]["name"], sorted(item["counter"])) for item in root["nftables"]
                                if "counter" in item)
    check("nft prints the counters in the shape kit reads", shape(live) == shape(recorded),
          f"{shape(live)} != {shape(recorded)}")

    # A refused table changes nothing.
    done = nft(rules.replace("policy accept;", "policy accept;\n\t\tnot a rule"))
    check("a table nft refuses is refused whole", done.returncode != 0)
    nextcloud.py(TALK, INTERNET, 10_000, 10_000, 2)
    check("and the one before keeps counting", (reset() or {}).get("up_nextcloud", 0) >= 10_000)

    # No apps: the table goes, and reading it is the helper's "nothing yet".
    done = nft(EMPTY)
    check("the empty list removes the table", done.returncode == 0 and TABLE not in sh(NFT, "list", "tables").stdout,
          done.stderr.strip())
    done = sh(NFT, "-j", "reset", "counters", "table", "inet", TABLE, check_=False)
    check("reading counters with no table fails with 'No such file or directory'",
          done.returncode != 0 and "No such file or directory" in done.stderr, done.stderr.strip())
    check("removing it again is fine", nft(EMPTY).returncode == 0)
    check("and every app reaches the internet again", all(reaches(ns, INTERNET) for ns in (jellyfin, myapp)))

    for peer in peers:
        peer.kill()
    for ns in (modem, pc, jellyfin, nextcloud, myapp):
        ns.proc.kill()
    failed = results.count(False)
    print(f"\n{len(results) - failed} ok, {failed} fail")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    if not NFT:
        sys.exit("nft is not installed (or set NFT to its path).")
    if os.environ.get("HEARTH_IN_NS") != "1":
        os.execvpe("unshare", ["unshare", "-rn", sys.executable, os.path.abspath(__file__), *sys.argv[1:]],
                   {**os.environ, "HEARTH_IN_NS": "1", "NFT": NFT})
    main()
