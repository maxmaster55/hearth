#!/usr/bin/env python3
"""Sends a home's traffic through a remote server for real: beacond as root
with systemd-networkd, nftables, dnsmasq and sing-box, in namespaces. The
remote server is sing-box too, set up as scripts/beacon-server.sh does it.

Usage, from the project root, after `cargo build -p beacond`:

    sudo python3 scripts/check-net-tunnel.py

Nothing outside the namespaces is touched. Needs what check-net-apply.py
needs, and `sing-box` and `openssl`.

The network: a PC and a TV at home, the router, the provider, and behind the
provider the remote server and a website that says who is asking.
"""
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
_spec = importlib.util.spec_from_file_location("check_net_apply", os.path.join(ROOT, "scripts", "check-net-apply.py"))
net = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(net)
run, until = net.run, net.until

HOME, SERVER, SITE = "203.0.113.7", "198.51.100.24", "198.51.100.80"
SNI = "www.example.com"
TV = "02:00:00:00:00:42"

# A site with TLS 1.3 for REALITY to stand in front of.
HTTPS = """
import http.server, ssl, sys
class Page(http.server.BaseHTTPRequestHandler):
    def do_GET(self): self.send_response(200); self.end_headers(); self.wfile.write(b"an ordinary site")
    def log_message(self, *a): pass
server = http.server.HTTPServer(("0.0.0.0", 443), Page)
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain(sys.argv[1], sys.argv[2])
context.set_alpn_protocols(["h2", "http/1.1"])
server.socket = context.wrap_socket(server.socket, server_side=True)
print("ready", flush=True)
server.serve_forever()
"""


def main():
    rules, base = net.load("check-net-rules"), net.load("check-server")
    check = base.check
    networkd = net.machine()
    work = tempfile.mkdtemp(prefix="beacon-tunnel-")
    provider, pc, tv, server, site = (rules.Ns() for _ in range(5))

    def wire(a, a_ns, b, b_ns):
        run("ip", "link", "add", a, "type", "veth", "peer", "name", b)
        for dev, ns in ((a, a_ns), (b, b_ns)):
            if ns:
                run("ip", "link", "set", dev, "netns", ns.pid)
                ns.run("ip", "link", "set", "lo", "up")
                ns.run("ip", "link", "set", dev, "up")
            else:
                run("ip", "link", "set", dev, "up")
    wire("wan0", None, "w0", provider)
    wire("lan0", None, "l0", pc)
    wire("lan1", None, "l1", tv)
    wire("s0", server, "s1", provider)
    wire("t0", site, "t1", provider)
    provider.run("ip", "addr", "add", "203.0.113.1/24", "dev", "w0")
    provider.run("ip", "link", "add", "br0", "type", "bridge")
    for dev in ("s1", "t1"):
        provider.run("ip", "link", "set", dev, "master", "br0")
    provider.run("ip", "link", "set", "br0", "up")
    provider.run("ip", "addr", "add", "198.51.100.1/24", "dev", "br0")
    provider.run("sh", "-c", "echo 1 > /proc/sys/net/ipv4/ip_forward")
    for ns, dev, ip in ((server, "s0", SERVER), (site, "t0", SITE)):
        ns.run("ip", "addr", "add", ip + "/24", "dev", dev)
        ns.run("ip", "route", "add", "default", "via", "198.51.100.1")
    tv.run("ip", "link", "set", "l1", "address", TV)
    for ns, dev, ip in ((pc, "l0", "192.168.1.10"), (tv, "l1", "192.168.1.42")):
        ns.run("ip", "addr", "add", ip + "/24", "dev", dev)
        ns.run("ip", "route", "add", "default", "via", "192.168.1.1")

    cert, key = os.path.join(work, "cert.pem"), os.path.join(work, "key.pem")
    run("openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes", "-days", "2",
        "-keyout", key, "-out", cert, "-subj", f"/CN={SNI}", "-addext", f"subjectAltName=DNS:{SNI}")
    pair = dict(line.split(": ") for line in run("sing-box", "generate", "reality-keypair").stdout.split("\n") if line)
    ident = run("sing-box", "generate", "uuid").stdout.strip()
    # The settings the setup script writes, filled in for this network.
    script = open(os.path.join(ROOT, "scripts", "beacon-server.sh")).read()
    text = script.split('cat > "$DIR/config.json" <<EOF\n')[1].split("\nEOF\n")[0]
    for name, value in (("$port", "443"), ("$id", ident), ("$private", pair["PrivateKey"]), ("$short", "0123456789abcdef"),
                        ("$sni", SNI)):
        text = text.replace(name, value)
    settings = json.loads(text)
    settings["inbounds"][0]["tls"]["reality"]["handshake"]["server"] = SITE
    far = os.path.join(work, "server.json")
    json.dump(settings, open(far, "w"))
    link = (f"vless://{ident}@{SERVER}:443?type=tcp&security=reality&pbk={pair['PublicKey']}&sid=0123456789abcdef"
            f"&sni={SNI}&fp=chrome&flow=xtls-rprx-vision#Dubai")

    procs = [
        provider.spawn("dnsmasq", "--keep-in-foreground", "--conf-file=/dev/null", "--port=0", "--interface=w0",
                       "--dhcp-range=203.0.113.7,203.0.113.7,1h", f"--dhcp-leasefile={work}/provider.leases",
                       f"--pid-file={work}/provider.pid", "--user=root"),
        # The DNS server Beacon is told to use, which notes who asked.
        site.spawn("dnsmasq", "--keep-in-foreground", "--conf-file=/dev/null", "--no-resolv", "--no-hosts", "--user=root",
                   "--log-queries", f"--log-facility={work}/dns.log", f"--pid-file={work}/dns.pid", "--local=/#/",
                   f"--host-record=site.example,{SITE}"),
    ]
    for args in ((rules.SERVER, "9000"), (HTTPS, cert, key)):
        procs.append(site.spawn(sys.executable, "-c", *args))
        procs[-1].stdout.readline()
    remote = [server.spawn("sing-box", "run", "-c", far)]

    data, log = os.path.join(work, "data"), open(os.path.join(work, "beacond.log"), "w")
    port = base.free_port()
    beacond = subprocess.Popen([net.BEACOND, "--bind", f"127.0.0.1:{port}", "--web", os.path.join(ROOT, "web-net"), "--data", data],
                               stderr=log, env={**os.environ, "BEACON_CONFIRM_SECS": "40"})
    until(lambda: "open http" in open(log.name).read())

    def who(ns):
        return rules.connect(ns, SITE, 9000)

    def asked():
        """Who asked the DNS server for site.example, last."""
        lines = [line for line in open(f"{work}/dns.log") if "query[A] site.example from" in line]
        return lines[-1].split()[-1] if lines else None

    def lookup(ns):
        code = f"import sys; sys.path.insert(0, {os.path.join(ROOT, 'scripts')!r})\n" \
               "import importlib; print(importlib.import_module('check-net-rules').dns('192.168.1.1', 'site.example'))"
        return ns.py(code).stdout.strip()

    try:
        _, _, cookie = base.request(port, "POST", "/api/setup", {"password": base.PASSWORD})
        ws = base.Socket(port, cookie.split(";")[0])

        def staged(want=lambda m: True, timeout=30.0):
            return ws.wait(lambda m: m["type"] == "staged" and want(m), timeout)

        def tunnel(state, timeout=40.0):
            return ws.wait(lambda m: m["type"] == "snapshot" and m["tunnel"]["state"] == state, timeout)

        def use(change):
            """Changes the draft, applies it and keeps it."""
            ws.send({"type": "discard"})
            config = staged(lambda m: not m["changes"])["draft"]
            change(config)
            ws.send({"type": "set_draft", "config": config})
            staged(lambda m: m["changes"])
            ws.send({"type": "apply"})
            staged(lambda m: m["confirm"] is not None)
            ws.send({"type": "keep"})
            staged(lambda m: m["confirm"] is None and not m["changes"])

        def router(config):
            config["wan"]["iface"], config["lan"]["ifaces"] = "wan0", ["lan0", "lan1"]
            config["dns"].update(upstream=[SITE], block_ads=False, block_adult=False)
        use(router)
        check("before, a website sees the home's own address", until(lambda: who(pc)) == HOME, who(pc))
        check("and lookups come from there", lookup(pc) == SITE and asked() == HOME, asked())

        ws.send({"type": "tunnel_link", "link": link})
        draft = staged(lambda m: m["draft"]["tunnel"]["host"] == SERVER)
        check("a link fills the server in", draft and draft["draft"]["tunnel"]["name"] == "Dubai")
        ws.send({"type": "test_tunnel"})
        said = ws.wait(lambda m: m["type"] in ("notice", "error") and "lookup" in m["text"], 20)
        check("the server can be tested before anything is applied", said and said["type"] == "notice", said)
        wrong = {**draft["draft"]["tunnel"], "id": "00000000-0000-4000-8000-000000000000"}
        ws.send({"type": "set_draft", "config": {**draft["draft"], "tunnel": wrong}})
        staged(lambda m: m["draft"]["tunnel"]["id"].startswith("00000000"))
        ws.send({"type": "test_tunnel"})
        said = ws.wait(lambda m: m["type"] == "error", 25)
        check("a test with a wrong login fails and says so", said and "did not answer" in said["text"], said)

        def on(config):
            config["tunnel"] = {**draft["draft"]["tunnel"], "enabled": True}
        use(on)
        check("the tunnel comes up", tunnel("up") is not None)
        seen = until(lambda: who(pc) == SERVER and SERVER)
        check("a website now sees the remote server's address", seen == SERVER, who(pc))
        check("lookups go through the server as well", lookup(pc) == SITE and asked() == SERVER, asked())
        check("the router itself still goes out the normal way", run("python3", "-c", rules.CONNECT.format(host=SITE, port=9000))
              .stdout.strip() == HOME)
        ping = pc.run("ping", "-n", "-c", "1", "-W", "1", "192.168.1.1")
        check("the home network is as it was", ping.returncode == 0 and rules.connect(pc, "192.168.1.42", 9) is None)
        secret = os.stat(os.path.join(data, "run", "sing-box.json")).st_mode & 0o007
        check("other users cannot read the server's login", secret == 0, oct(secret))

        # networkd takes routing rules it does not know away.
        run("ip", "-4", "rule", "del", "pref", "3051")
        check("without its routing rule nothing leaks", who(pc) in (None, SERVER), who(pc))
        check("the rule is put back", until(lambda: who(pc) == SERVER))
        for pid in net.processes("sing-box", os.path.join(data, "run")):
            os.kill(pid, 9)
        leaks = [who(pc) for _ in range(3)]
        check("while sing-box is dead nothing leaks", HOME not in leaks, leaks)
        check("sing-box is started again and traffic flows", until(lambda: who(pc) == SERVER, 20))

        # The server goes away.
        remote[-1].kill()
        remote[-1].wait()
        check("a website cannot be reached without the server", who(pc) is None, who(pc))
        gone = tunnel("down", 60)
        check("it is reported", gone and any(a["key"] == "tunnel" for a in gone["alerts"]), gone and gone["alerts"])
        check("and still nothing leaks", who(pc) is None and lookup(pc) != SITE, who(pc))
        use(lambda config: config["tunnel"].update(fallback="direct"))
        check("with the normal way out allowed, traffic uses it", until(lambda: who(pc) == HOME, 60), who(pc))
        check("and so do lookups", until(lambda: lookup(pc) == SITE and asked() == HOME, 60), asked())
        remote.append(server.spawn("sing-box", "run", "-c", far))
        check("it goes back to the server by itself", until(lambda: who(pc) == SERVER, 60), who(pc))
        check("with its lookups", until(lambda: lookup(pc) == SITE and asked() == SERVER, 15), asked())

        # Only the TV.
        def chosen(config):
            config["tunnel"].update(who="chosen", fallback="block")
            config["devices"].append({"mac": TV, "tunnel": True, "bed_from": "23:00", "bed_to": "07:00"})
        use(chosen)
        check("a chosen device goes through the server", until(lambda: who(tv) == SERVER, 30), who(tv))
        check("the others do not", who(pc) == HOME, who(pc))

        def blocked(config):
            next(d for d in config["devices"] if d["mac"] == TV)["blocked"] = True
        use(blocked)
        check("blocking a device holds for the tunnel too", until(lambda: tunnel("up") and who(tv) is None) and who(tv) is None, who(tv))

        use(lambda config: config["tunnel"].update(enabled=False))
        check("switched off, everything is as before", until(lambda: who(pc) == HOME) and not net.exists("beacon-tun")
              and "3051:" not in run("ip", "rule").stdout and not net.processes("sing-box", os.path.join(data, "run")))
    finally:
        for proc in (beacond, networkd, *procs, *remote, *(ns.proc for ns in (provider, pc, tv, server, site))):
            proc.kill()
        if base.failed:
            print("--- beacond output ---")
            print(open(log.name).read()[-3000:])
        shutil.rmtree(work, ignore_errors=True)
    print(f"\n{'FAILED' if base.failed else 'all ok'}")
    sys.exit(1 if base.failed else 0)


if __name__ == "__main__":
    if os.geteuid() != 0:
        sys.exit("check-net-tunnel: run it as root; it works in namespaces of its own")
    tools = ("nft", "dnsmasq", "ip", "unshare", "nsenter", "dbus-daemon", "networkctl", "sing-box", "openssl")
    missing = [tool for tool in tools if not shutil.which(tool)]
    if missing or not os.path.exists(net.NETWORKD):
        sys.exit(f"check-net-tunnel: not installed: {', '.join(missing) or 'systemd-networkd'}")
    if not os.path.exists(net.BEACOND):
        sys.exit(f"{net.BEACOND} is missing; run cargo build -p beacond")
    if os.environ.get("BEACON_IN_NS") != "1":
        os.environ["BEACON_IN_NS"] = "1"
        os.execvp("unshare", ["unshare", "--net", "--mount", "--pid", "--fork", "--kill-child", "--mount-proc",
                              sys.executable, os.path.abspath(__file__)])
    main()
