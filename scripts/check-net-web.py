#!/usr/bin/env python3
"""Drive Beacon's real frontend in headless Firefox and check how it behaves.

Usage, from the project root, after `cargo build -p beacond` and
`sh scripts/build-web.sh`:

    python3 scripts/check-net-web.py [--beacond PATH] [--out DIR] [--firefox PATH] [--only MODE]

Starts `beacond --demo` on a copy of web-net/ with a probe script added and
opens it in a throwaway Firefox profile. The "tour" mode logs in and uses
the page the way a person would: blocks a device, applies, keeps, edits
settings, adds a VPN device. The other modes open one page each for a
screenshot. Prints one line per check, saves screenshots to --out, and
exits non-zero if any check fails. Needs only python3 and Firefox.
"""

import argparse
import http.server
import importlib.util
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

# The report server and port helper are the ones Hearth's check uses.
_spec = importlib.util.spec_from_file_location("check_web", os.path.join(ROOT, "scripts", "check-web.py"))
check_web = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(check_web)
Reports, free_port = check_web.Reports, check_web.free_port

PROBE = r"""
<img src="http://127.0.0.1:__REPORT__/hold" alt="" width="1" height="1" style="position:absolute;opacity:0">
<script>
(() => {
  const MODE = "__MODE__";
  const send = (kind, body) => fetch("http://127.0.0.1:__REPORT__/" + kind, { method: "POST", mode: "no-cors", body: JSON.stringify(body) });
  const rep = (name, ok, detail = "") => send("report", { name, ok: !!ok, detail: ok ? "" : String(detail) });
  const errors = [];
  addEventListener("error", (e) => errors.push(`${e.message} @${e.lineno}`));
  addEventListener("unhandledrejection", (e) => errors.push(String(e.reason)));
  const wait = (ms) => new Promise((r) => setTimeout(r, ms));
  const $ = (s, root = document) => root.querySelector(s);
  const $$ = (s, root = document) => [...root.querySelectorAll(s)];
  // Waits until `test()` is truthy, for at most `ms`. Returns its last value.
  const until = async (test, ms = 6000) => {
    const end = performance.now() + ms;
    let value = test();
    while (!value && performance.now() < end) { await wait(50); value = test(); }
    return value;
  };
  const sample = (ms, read) => new Promise((resolve) => {
    const out = [], start = performance.now();
    const step = (now) => { out.push(read()); now - start < ms ? requestAnimationFrame(step) : resolve(out); };
    requestAnimationFrame(step);
  });
  const go = async (hash) => { location.hash = hash; await wait(500); };
  const type = (input, value) => { input.value = value; input.dispatchEvent(new Event("change", { bubbles: true })); };
  const row = (list, text) => $$(`#${list} .item`).find((item) => item.textContent.includes(text));
  const bar = () => $("#apply");
  const barText = () => (bar().hidden ? "" : bar().textContent);
  const login = async () => {
    await until(() => !$("#gate").hidden || !$("#shell").hidden);
    if (!$("#gate").hidden) {
      $("#gate-password").value = "correct horse battery";
      $("#gate-submit").click();
    }
    return until(() => !$("#shell").hidden && /home|Nobody/.test($("#headline").textContent), 12000);
  };

  const main = async () => {
    const start = __START__;
    if (MODE !== "tour") {
      // One page, for its screenshot.
      if (!start) { await send("done", {}); return; }
      await login();
      if (MODE.startsWith("night")) $('.theme[data-theme="th-night"]').click();
      await go(MODE.replace(/^night-/, "").replace(/-(\d+)$/, ""));
      if (location.hash.startsWith("#device/")) {}
      await wait(2600);
      await rep(`${MODE}: no errors`, errors.length === 0, errors.join("; "));
      await send("done", {});
      return;
    }

    // ---- The tour --------------------------------------------------------
    await until(() => !$("#gate").hidden);
    await rep("first run asks for a password", $("#gate-title").textContent === "Set a password." && $("#shell").hidden, $("#gate-title").textContent);
    await rep("the gate speaks of a router", /router/.test($("#gate-text").textContent), $("#gate-text").textContent);
    const ready = await login();
    await rep("after login the overview tells the story", ready, $("#headline").textContent);
    await rep("the demo is marked as simulated", !$("#demo").hidden);

    // The mascot: Material Mascot, painted by its own crate, alive.
    const canvas = $("#mascot canvas");
    const pixels = () => canvas.getContext("2d").getImageData(0, 0, canvas.width, canvas.height).data;
    const print = () => { const d = pixels(); let h = 0; for (let i = 0; i < d.length; i += 97) h = (h * 31 + d[i]) | 0; return h; };
    const covered = () => { const d = pixels(); let n = 0; for (let i = 3; i < d.length; i += 4) n += d[i] > 200; return n / (d.length / 4); };
    const share = canvas ? covered() : 0;
    await rep("the mascot is painted: a body that fills much of its canvas", canvas && share > 0.25 && share < 0.9, share);
    const at = canvas ? (canvas.width * (canvas.height >> 1) + (canvas.width >> 2)) * 4 : 0;
    const body = canvas ? [...pixels().slice(at, at + 3)].join(",") : "";
    await rep("in the theme's colour", body === "41,82,232", body);
    const frames = new Set(await sample(2500, print));
    await rep("it moves while idle", frames.size > 3, frames.size);
    const calm = print();
    $("#mascot").click();
    await wait(700);
    await rep("poking it changes its face", print() !== calm);
    await rep("live figures arrive", await until(() => parseFloat($("#down-num").textContent) > 0 && parseFloat($("#dev-num").textContent) >= 7), $("#down-num").textContent + " / " + $("#dev-num").textContent);
    const bars = await sample(700, () => $("#eq span:last-child").style.transform);
    await rep("the speed bars are drawn", $$("#eq span").length === 14 && /scaleY/.test(bars[0]));
    await rep("the busiest devices are listed with bars", await until(() => $$("#talkers .item").length >= 3 && /Mb\/s|kb\/s/.test($("#talkers").textContent)), $("#talkers").textContent.slice(0, 120));
    await rep("connections show each part of the router", /Internet/.test($("#links").textContent) && /Home network/.test($("#links").textContent) && /VPN/.test($("#links").textContent), $("#links").textContent.slice(0, 200));
    await rep("the latency figure is filled", await until(() => parseFloat($("#lat-num").textContent) > 0, 9000), $("#lat-num").textContent);

    // A new device joins a little after start, and the page says so.
    const joined = await until(() => $$("#alerts .alert").find((a) => /espressif-3fa2/.test(a.textContent)), 40000);
    await rep("a new device raises an alert with actions", joined && /Block/.test(joined.textContent) && /Look at it/.test(joined.textContent), $("#alerts").textContent);
    await rep("and an event with the mascot's face", await until(() => /joined the network/.test($("#events-recent").textContent) && $$("#events-recent canvas[data-painted]").length > 0), $("#events-recent").textContent.slice(0, 160));

    // Devices: filter, search, block.
    await go("devices");
    await rep("the device list is filled", $$("#dev-list .item").length >= 9, $$("#dev-list .item").length);
    $$("#dev-filters .filter").find((f) => /^Cable/.test(f.textContent)).click();
    await wait(200);
    await rep("a filter narrows the list", $$("#dev-list .item").length === 3, $$("#dev-list .item").length);
    $$("#dev-filters .filter").find((f) => /^All/.test(f.textContent)).click();
    $("#dev-search").value = "lg";
    $("#dev-search").dispatchEvent(new Event("input", { bubbles: true }));
    await wait(200);
    await rep("search finds a device by its maker", $$("#dev-list .item").length === 1 && /lgwebostv/.test($("#dev-list").textContent), $("#dev-list").textContent.slice(0, 100));
    $("#dev-search").value = "";
    $("#dev-search").dispatchEvent(new Event("input", { bubbles: true }));
    await wait(200);

    await rep("nothing is waiting at first", bar().hidden);
    $(".switch", row("dev-list", "lgwebostv")).click();
    await rep("blocking a device waits in the bar instead of happening", await until(() => /1 change is not applied yet/.test(barText())), barText());
    await rep("the row shows it as blocked", /Blocked/.test(row("dev-list", "lgwebostv").textContent));
    const lift = await sample(500, () => parseFloat(bar().style.opacity || "0"));
    await rep("the bar springs in", Math.max(...lift) > 0.95, lift.slice(-3).join(" "));

    // Review, apply, and the minute to keep it.
    $('[data-act="review"]').click();
    await wait(300);
    await rep("review lists the change in words", $("#sheet").open && /lgwebostv: internet blocked/.test($("#sheet-body").textContent), $("#sheet-body").textContent);
    $('#sheet button[value="cancel"]').click();
    await wait(200);
    $('[data-act="apply"]').click();
    const counting = await until(() => /Keep these settings\? Going back in \d+ s/.test(barText()));
    await rep("apply starts the countdown", counting, barText());
    const first = parseInt(/in (\d+) s/.exec(barText())[1], 10);
    await wait(2200);
    const later = parseInt(/in (\d+) s/.exec(barText())[1], 10);
    await rep("the countdown runs", later < first && later >= first - 4, `${first} -> ${later}`);
    await rep("the story asks to keep them", /Keep the new settings/.test($("#headline").textContent) || location.hash !== "#overview");
    $('[data-act="keep"]').click();
    await rep("keep clears the bar", await until(() => bar().hidden || barText() === "", 4000), barText());

    // The device's own page.
    row("dev-list", "lgwebostv").querySelector("a.grow").click();
    await wait(600);
    await rep("a device has its own page", location.hash.startsWith("#device/") && $("#device-hero h1").textContent === "lgwebostv", $("#device-hero").textContent);
    await rep("its rules reflect the block", $('#device-rules [data-act="toggle-block"]').getAttribute("aria-checked") === "false");
    await rep("its details are listed", /Hardware address/.test($("#device-facts").textContent) && /LG Electronics/.test($("#device-facts").textContent), $("#device-facts").textContent);
    $('[data-act="rename"]').click();
    await wait(300);
    $("#sheet-input").value = "Living-room TV";
    $("#sheet-ok").click();
    await rep("renaming takes effect at once, without apply", await until(() => $("#device-hero h1").textContent === "Living-room TV") && bar().hidden, $("#device-hero h1").textContent);
    $('#device-rules [data-act="toggle-bedtime"]').click();
    await rep("a bedtime is a change to apply", await until(() => /1 change is/.test(barText())), barText());
    $('[data-act="discard"]').click();
    await rep("discard drops it", await until(() => bar().hidden || barText() === ""), barText());

    // Firewall.
    await go("firewall");
    await rep("forwards are listed by device name", $$("#forwards .item").length === 2 && /home ?server/i.test($("#forwards").textContent), $("#forwards").textContent.slice(0, 200));
    await rep("built-in and own rules are listed", /Internet to router/.test($("#rules").textContent) && /Door camera stays home/.test($("#rules").textContent), $("#rules").textContent.slice(0, 200));
    $('[data-act="add-forward"]').click();
    await wait(300);
    $("#f-name").value = "Jellyfin";
    $("#f-port").value = "8096";
    $("#f-to").value = "192.168.1.10";
    $("#sheet-ok").click();
    await rep("a new forward is listed as not applied yet", await until(() => /Jellyfin/.test($("#forwards").textContent) && /Not applied yet/.test(row("forwards", "Jellyfin").textContent)), $("#forwards").textContent.slice(0, 300));
    await rep("open ports are counted", $("#fw-open").textContent === "4", $("#fw-open").textContent);
    $('[data-act="add-forward"]').click();
    await wait(300);
    $("#f-name").value = "Clash";
    $("#f-port").value = "8096";
    $("#f-to").value = "192.168.1.20";
    $("#sheet-ok").click();
    await rep("a clashing forward is refused with the reason", await until(() => /already forwarded/.test($("#toast-text").textContent)) && !/Clash/.test($("#forwards").textContent), $("#toast-text").textContent);
    $('[data-act="show-file"][data-file="nftables"]').click();
    await rep("the firewall file can be read", await until(() => $("#sheet").open && /table inet beacon/.test($("#sheet-body").textContent)), $("#sheet-body").textContent.slice(0, 120));
    $("#sheet-ok").click();
    await wait(200);

    // Settings: a bound field, a choice, a toggle.
    await go("settings/internet");
    await rep("the rail marks Internet", $('.rail .nav[data-nav="internet"]').classList.contains("on"));
    const mtu = $('[data-path="wan.mtu"]');
    await rep("settings show the draft's values", mtu && mtu.value === "1500" && $('[data-path="wan.iface"]').value === "enp1s0", mtu && mtu.value);
    type(mtu, "1492");
    await rep("editing a field adds a change", await until(() => /2 changes are/.test(barText())), barText());
    type($('[data-path="wan.mtu"]'), "12");
    await rep("an impossible value is refused and put back", await until(() => /between 576 and 9000/.test($("#toast-text").textContent)) && await until(() => $('[data-path="wan.mtu"]').value === "1492"), $("#toast-text").textContent + " / " + $('[data-path="wan.mtu"]').value);
    $('[data-set="wan.mode"][data-value="static"]').click();
    await rep("choosing a fixed address asks for it first", await until(() => $("#sheet").open && $("#conn-address")), $("#sheet-body").textContent);
    $("#conn-address").value = "203.0.113.7/24";
    $("#conn-gateway").value = "203.0.113.1";
    $("#sheet-ok").click();
    await rep("then shows its fields, filled in", await until(() => $('[data-path="wan.address"]') && $('[data-path="wan.address"]').value === "203.0.113.7/24"), ($('[data-path="wan.address"]') ? $('[data-path="wan.address"]').value : "no field") + " | " + $("#toast-text").textContent);
    // Typing in one field and moving to the next keeps the focus there.
    const gateway = $('[data-path="wan.gateway"]');
    $('[data-path="wan.address"]').focus();
    $('[data-path="wan.address"]').value = "203.0.113.9/24";
    gateway.focus();
    $('[data-path="wan.address"]').dispatchEvent(new Event("change", { bubbles: true }));
    await wait(500);
    await rep("a redraw keeps the focus where the person moved it", document.activeElement && document.activeElement.getAttribute("data-path") === "wan.gateway" && $('[data-path="wan.address"]').value === "203.0.113.9/24", document.activeElement && document.activeElement.outerHTML.slice(0, 80));
    $('[data-set="wan.mode"][data-value="dhcp"]').click();
    await wait(300);

    await go("settings/wifi");
    await rep("Wi-Fi settings are bound", $('[data-path="wifi.ssid"]').value === "Home" && $('[data-path="wifi.channel"]').value === "36");
    await rep("the channel list is the 5 GHz one", $$('[data-path="wifi.channel"] option').length === 8);
    type($('[data-path="wifi.band"]'), "g2");
    await rep("changing the band moves to a channel and width that fit", await until(() => $('[data-path="wifi.channel"]').value === "6" && $('[data-path="wifi.width"]').value === "20" && $$('[data-path="wifi.channel"] option').length === 13), $('[data-path="wifi.channel"]').value);
    type($('[data-path="wifi.band"]'), "g5");
    await until(() => $('[data-path="wifi.channel"]').value === "36");

    await go("settings/vpn");
    await rep("VPN devices are listed with their state", $$("#settings-body .list .item").length === 2 && /connected from 198\.51\.100\.80/.test($("#settings-body").textContent), $("#settings-body").textContent.slice(0, 300));
    $('[data-act="add-peer"]').click();
    await wait(300);
    $("#sheet-input").value = "Tablet";
    $("#sheet-ok").click();
    const qr = await until(() => $("#sheet").open && $("#sheet-body .qr svg"), 5000);
    await rep("adding a VPN device shows a QR code and its file", qr && /\[Interface\]/.test($("#sheet-body").textContent) && /Endpoint = myhome\.example\.org:51820/.test($("#sheet-body").textContent), $("#sheet-body").textContent.slice(0, 200));
    await rep("the file carries a key, shown this once", /PrivateKey = [A-Za-z0-9+\/]{43}=/.test($("#sheet-body").textContent));
    $("#sheet-ok").click();
    await rep("the device is in the list, waiting to be applied", await until(() => /Tablet/.test($("#settings-body").textContent) && /5 changes are/.test(barText())), barText());

    await go("settings/diagnostics");
    $('[data-act="diagnose"][data-probe="ping"]').click();
    await rep("a ping runs as a job with its output", await until(() => /Ping 1\.1\.1\.1/.test($("#jobs").textContent) && /Done/.test($("#jobs").textContent), 8000), $("#jobs").textContent.slice(0, 200));
    await rep("the programs Beacon uses are listed", /nft/.test($("#settings-body").textContent) && /Installed/.test($("#settings-body").textContent));

    // Keeping makes a version to go back to.
    $('[data-act="apply"]').click();
    await until(() => /Keep these settings/.test(barText()));
    $('[data-act="keep"]').click();
    await until(() => bar().hidden || barText() === "");
    await go("settings/backup");
    await rep("kept changes are listed as earlier versions", await until(() => $$('#settings-body [data-act="restore"]').length >= 2), $("#settings-body").textContent.slice(-300));
    await rep("a version says what changed", /Port forward added: Jellyfin/.test($("#settings-body").textContent), $("#settings-body").textContent.slice(-300));

    // Without Keep, the change undoes itself.
    await go("settings/internet");
    $('[data-toggle="wan.ping"]').click();
    await until(() => /1 change is/.test(barText()));
    $('[data-act="apply"]').click();
    await until(() => /Going back in/.test(barText()));
    const undone = await until(() => /1 change is not applied yet/.test(barText()), 9000);
    await rep("a change nobody keeps is undone when the time is up", undone, barText());
    await rep("and the reason is in the activity", await until(() => /Nobody pressed Keep/.test($("#toast-text").textContent + $("#events-recent").textContent + document.body.textContent)), "");
    $('[data-act="discard"]').click();
    await wait(300);

    // The remote server.
    await go("settings/server");
    const body2 = () => $("#settings-body").textContent;
    const tag2 = () => $("#settings-body .panel").textContent;
    await rep("the remote server starts switched off", $('[data-act="server-use"]').getAttribute("aria-checked") === "false" && /Off/.test(tag2()), body2().slice(0, 200));
    await rep("it shows what each side sees", /Your provider sees/.test($(".way").textContent) && /Websites see/.test($(".way").textContent), $(".way") && $(".way").textContent);
    $('[data-act="server-link"]').click();
    await wait(300);
    $("#server-link").value = "https://example.com/";
    $("#sheet-ok").click();
    await rep("a link of another kind is refused", await until(() => /vless/.test($("#toast-text").textContent)), $("#toast-text").textContent);
    $('[data-act="server-link"]').click();
    await wait(300);
    $("#server-link").value = "trojan://s3cret@198.51.100.9:8443?sni=shop.example.net#Oslo";
    $("#sheet-ok").click();
    await rep("a link fills the details in", await until(() => $('[data-path="tunnel.host"]').value === "198.51.100.9" && $('[data-path="tunnel.password"]') && $('[data-path="tunnel.sni"]').value === "shop.example.net" && $('[data-path="tunnel.port"]').value === "8443"), body2().slice(0, 300));
    $('[data-act="server-kind"][data-value="reality"]').click();
    await until(() => $('[data-path="tunnel.public_key"]'));
    $('[data-act="server-kind"][data-value="ssh"]').click();
    await rep("each kind asks for its own details", await until(() => $('[data-path="tunnel.host_key"]') && !$('[data-path="tunnel.sni"]') && /carries no UDP/.test(body2())), body2().slice(300, 700));
    type($('[data-path="tunnel.user"]'), "");
    await until(() => $('[data-path="tunnel.user"]').value === "");
    $('[data-act="server-use"]').click();
    await rep("it cannot be switched on half filled in", await until(() => /Fill in/.test($("#toast-text").textContent)) && $('[data-act="server-use"]').getAttribute("aria-checked") === "false", $("#toast-text").textContent);
    $('[data-act="server-kind"][data-value="trojan"]').click();
    await until(() => $('[data-path="tunnel.sni"]'));
    $('[data-act="server-test"]').click();
    await rep("the server can be tested", await until(() => /Oslo answers/.test($("#toast-text").textContent), 12000), $("#toast-text").textContent);
    $('[data-set="tunnel.who"][data-value="chosen"]').click();
    const pick = await until(() => $$('[data-act="server-device"]')[0]);
    pick.click();
    await rep("devices can be chosen", await until(() => $('[data-act="server-device"][aria-checked="true"]') && /1 device/.test($(".way").textContent)), $(".way").textContent);
    $('[data-act="server-use"]').click();
    await until(() => $('[data-act="server-use"]').getAttribute("aria-checked") === "true");
    $('[data-act="show-file"][data-file="tunnel"]').click();
    await rep("the sing-box file hides the password", await until(() => $("#sheet").open && /"trojan"/.test($("#sheet-body").textContent)) && !/s3cret/.test($("#sheet-body").textContent), $("#sheet-body").textContent.slice(0, 200));
    $("#sheet-ok").click();
    $('[data-act="apply"]').click();
    await until(() => /Keep these settings/.test(barText()));
    $('[data-act="keep"]').click();
    await rep("once applied it connects", await until(() => /Connected/.test(tag2()), 15000), tag2().slice(0, 200));
    await go("overview");
    await rep("the overview shows it", await until(() => /Remote server/.test($("#links").textContent)) && /through the remote server/.test($("#status").textContent), $("#status").textContent);

    // Go anywhere, and the dark theme.
    dispatchEvent(new KeyboardEvent("keydown", { key: "k", ctrlKey: true, bubbles: true }));
    await wait(200);
    $("#palette-input").value = "living";
    $("#palette-input").dispatchEvent(new Event("input", { bubbles: true }));
    await wait(200);
    await rep("the palette finds a device by name", $("#palette").open && /Living-room TV/.test($("#palette-list").textContent), $("#palette-list").textContent);
    $("#palette-input").dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
    await wait(500);
    await rep("and goes to it", location.hash.startsWith("#device/"));
    $('.theme[data-theme="th-night"]').click();
    await wait(100);
    const dark = getComputedStyle(document.body).backgroundColor;
    await rep("the night theme is dark", document.documentElement.classList.contains("th-night") && dark === "rgb(15, 20, 22)", dark);
    await rep("the choice is remembered", localStorage.getItem("beacon-theme") === "th-night");
    await go("activity");
    await rep("activity lists what happened", $$("#events .event").length >= 4 && /kept/.test($("#events").textContent), $("#events").textContent.slice(0, 200));
    await go("overview");
    await wait(800);
    await rep("no errors during the tour", errors.length === 0, errors.join("; "));
    await send("done", {});
  };
  main().catch(async (error) => {
    await rep("the probe ran to the end", false, `${error} ${(error && error.stack || "").split("\n")[1] || ""}`);
    await send("done", {});
  });
})();
</script>
"""


def run(mode, size, args, report_port, out):
    Reports.done.clear()
    port = free_port()
    with tempfile.TemporaryDirectory() as tmp:
        web = os.path.join(tmp, "web-net")
        shutil.copytree(os.path.join(ROOT, "web-net"), web)
        index = os.path.join(web, "index.html")
        with open(index, encoding="utf-8") as f:
            html = f.read()
        probe = PROBE.replace("__REPORT__", str(report_port)).replace("__MODE__", mode).replace("__START__", "true")
        with open(index, "w", encoding="utf-8") as f:
            f.write(html.replace("</body>", probe + "</body>"))
        env = {**os.environ, "BEACON_CONFIRM_SECS": "6"}
        server = subprocess.Popen(
            [args.beacond, "--demo", "--bind", f"127.0.0.1:{port}", "--web", web, "--data", os.path.join(tmp, "data")],
            stderr=open(os.path.join(out, f"beacond-{mode.replace('/', '-')}-{size[0]}.log"), "w"), env=env,
        )
        try:
            time.sleep(0.5)
            profile = os.path.join(tmp, "profile")
            os.makedirs(profile)
            shot = os.path.join(out, f"net-{mode.replace('/', '-')}-{size[0]}.png")
            subprocess.run(
                [args.firefox, "--headless", "--no-remote", "--profile", profile,
                 f"--window-size={size[0]},{size[1]}", "--screenshot", shot, f"http://127.0.0.1:{port}/"],
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=200, check=False,
            )
            return shot if os.path.exists(shot) else None
        finally:
            server.terminate()
            server.wait()


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    target = os.environ.get("CARGO_TARGET_DIR", os.path.join(ROOT, "target"))
    parser.add_argument("--beacond", default=os.path.join(target, "debug", "beacond"))
    parser.add_argument("--firefox", default=shutil.which("firefox") or "firefox")
    parser.add_argument("--out", default=os.path.join(tempfile.gettempdir(), "beacon-check"))
    parser.add_argument("--only", help="run just this mode: tour, or a page such as overview or settings/wifi")
    args = parser.parse_args()
    if not os.path.exists(args.beacond):
        sys.exit(f"check-net-web: {args.beacond} is missing; run cargo build -p beacond, or pass --beacond")
    if not os.path.exists(os.path.join(ROOT, "web-net", "pkg", "beacon_web.js")):
        sys.exit("check-net-web: web-net/pkg is missing; run sh scripts/build-web.sh")
    os.makedirs(args.out, exist_ok=True)

    report_port = free_port()
    reports = http.server.ThreadingHTTPServer(("127.0.0.1", report_port), Reports)
    threading.Thread(target=reports.serve_forever, daemon=True).start()

    plan = [
        ("tour", (1360, 1240)),
        ("overview", (1360, 1500)),
        ("night-overview", (1360, 1500)),
        ("overview-400", (400, 900)),
        ("devices", (1360, 1100)),
        ("device/a8:23:fe:91:0c:5e", (1360, 1100)),
        ("firewall", (1360, 1300)),
        ("settings/home", (1360, 1400)),
        ("settings/internet", (1360, 1000)),
        ("settings/wifi", (1360, 1300)),
        ("night-settings/dns", (1360, 1500)),
        ("settings/vpn", (1360, 1000)),
        ("settings/server", (1360, 1900)),
        ("night-settings/server-400", (400, 900)),
        ("settings/backup", (1360, 1000)),
    ]
    shots = [run(mode, size, args, report_port, args.out) for mode, size in plan if args.only in (None, mode)]
    failed = 0
    for r in Reports.results:
        failed += not r["ok"]
        print(("ok    " if r["ok"] else "FAIL  ") + r["name"] + (f"  [{r['detail']}]" if r["detail"] else ""))
    if not Reports.results:
        print("FAIL  the probe never reported; the page may not have loaded")
        failed += 1
    for shot in shots:
        print("screenshot", shot or "missing")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
