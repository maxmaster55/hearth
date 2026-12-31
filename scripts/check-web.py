#!/usr/bin/env python3
"""Drive the real frontend in headless Firefox and check how it behaves.

Usage, from the project root, after `cargo build -p hearthd` and
`sh scripts/build-web.sh`:

    python3 scripts/check-web.py [--hearthd PATH] [--out DIR] [--firefox PATH]

Starts `hearthd --demo` on a copy of web/ with a probe script added, opens it
in a throwaway Firefox profile, and has the probe click, hover and sample the
springs frame by frame. Prints one line per check, saves a screenshot of each
run to --out, and exits non-zero if any check fails. Needs only python3 and
Firefox.
"""

import argparse
import http.server
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

PROBE = r"""
<img src="http://127.0.0.1:__REPORT__/hold" alt="" width="1" height="1" style="position:absolute;opacity:0">
<script>
(() => {
  const MODE = "__MODE__";
  const send = (kind, body) => fetch("http://127.0.0.1:__REPORT__/" + kind, { method: "POST", mode: "no-cors", body: JSON.stringify(body) });
  const rep = (name, ok, detail = "") => send("report", { name, ok: !!ok, detail: String(detail) });
  const errors = [];
  addEventListener("error", (e) => errors.push(`${e.message} @${e.lineno}`));
  addEventListener("unhandledrejection", (e) => errors.push(String(e.reason)));
  const wait = (ms) => new Promise((r) => setTimeout(r, ms));
  const $ = (s, root = document) => root.querySelector(s);
  const $$ = (s, root = document) => [...root.querySelectorAll(s)];
  // Reads `read()` on every animation frame for `ms` milliseconds.
  const sample = (ms, read) => new Promise((resolve) => {
    const out = [], start = performance.now();
    const step = (now) => { out.push(read()); now - start < ms ? requestAnimationFrame(step) : resolve(out); };
    requestAnimationFrame(step);
  });
  const num = (text, re) => { const m = re.exec(text || ""); return m ? parseFloat(m[1]) : 0; };
  const knobX = (tile) => num($(".knob", tile).style.transform, /translateX\(([-\d.]+)px/);
  const turn = (tile) => num($(".avatar", tile).style.transform, /rotate\(([-\d.]+)deg/);
  const maxStep = (xs) => xs.slice(1).reduce((m, x, i) => Math.max(m, Math.abs(x - xs[i])), 0);
  const round = (xs) => xs.map((x) => Math.round(x * 10) / 10).join(" ");
  const tileOf = (name) => $$("#grid .tile").find((t) => $(".tile-name", t).textContent === name);
  // The mascot's canvas: a cheap fingerprint of a frame, how much of it the
  // body covers, and its most common opaque colour.
  const mascotPixels = () => { const c = $("#mascot canvas"); return c.getContext("2d").getImageData(0, 0, c.width, c.height).data; };
  const mascotPrint = () => { const d = mascotPixels(); let h = 0; for (let i = 0; i < d.length; i += 97) h = (h * 31 + d[i]) | 0; return h; };
  const mascotCover = () => { const d = mascotPixels(); let n = 0; for (let i = 3; i < d.length; i += 4) n += d[i] > 200; return n / (d.length / 4); };
  const mascotColour = () => {
    const d = mascotPixels(), count = new Map();
    for (let i = 0; i < d.length; i += 4) if (d[i + 3] === 255) { const k = `${d[i]},${d[i + 1]},${d[i + 2]}`; count.set(k, (count.get(k) || 0) + 1); }
    return [...count].sort((a, b) => b[1] - a[1])[0]?.[0] || "";
  };

  const gateVisible = () => !$("#gate").hidden;
  const submit = async (password) => {
    $("#gate-password").value = password;
    $("#gate-form").requestSubmit();
    await wait(900);
  };

  const main = async () => {
    // A fresh server has no password: the first-run screen comes first.
    await wait(1200);
    if (MODE === "gate") { await send("done", {}); return; }
    if (MODE === "probe") {
      await rep("first run asks for a password and hides the app", gateVisible() && $("#gate-title").textContent === "Set a password." && $("#shell").hidden, $("#gate-title").textContent);
      await rep("no setup code is asked for on the server itself", $("#gate-code-field").hidden);
      await submit("short");
      await rep("a short password is refused with a reason", gateVisible() && /8 characters/.test($("#gate-error").textContent), $("#gate-error").textContent);
    }
    await submit("correct horse battery");
    if (MODE === "probe") await rep("setting the password opens the app", !gateVisible() && !$("#shell").hidden);
    await wait(2600);
    // Started with --app-domain box.test: apps open at their own names.
    if (MODE === "names") {
      location.hash = "#apps";
      await wait(1200);
      const open = $(".tile-open", tileOf("Jellyfin"));
      await rep("with an app domain a tile opens the app at its own name", open && !open.hidden && open.href === "http://jellyfin.box.test/", open && open.href);
      location.hash = "#app/immich";
      await wait(1500);
      await rep("the app page opens the app at its name and shows the name", $("#app-open").href === "http://immich.box.test/" && /At immich\.box\.test\./.test($("#app-sub").textContent), `${$("#app-open").href} ${$("#app-sub").textContent}`);
      await send("done", {});
      return;
    }
    // Started with an agent, played by scripts/fake-hermes.py.
    if (MODE === "agent") {
      await rep("an agent adds its page to the rail", !$("#nav-agent").hidden);
      location.hash = "#agent";
      await wait(700);
      const state = () => $("#agent-state").textContent;
      const say = (text) => { $("#agent-text").value = text; $("#agent-form").requestSubmit(); };
      const soon = async (test) => { for (let i = 0; i < 60 && !test(); i++) await wait(100); return test(); };
      const idle = () => soon(() => state() === "Ready when you are." && $("#agent-stop").hidden);
      await rep("the mascot sits on the agent page", $("#agent-face canvas").width > 50);
      $("#agent-start button").click();
      await soon(() => $$(".agent-reply").length === 1);
      await idle();
      await rep("a question is answered after a look around", /^Up 3 days\./.test($(".agent-reply").textContent) && $$(".agent-tool").length === 1 && $(".agent-tool code").textContent === "uptime", $("#agent-log").textContent);
      await rep("what the agent says is text, never markup", !$(".agent-log img") && !window.pwned && /<img/.test($(".agent-reply").textContent));
      say("please restart jellyfin");
      await soon(() => $(".agent-ask"));
      await rep("a change asks first, with the reason and the exact command", $(".agent-ask pre").textContent === "docker restart jellyfin" && /stopped answering/.test($(".agent-ask p").textContent) && state() === "Waiting for your answer.", $(".agent-ask").textContent);
      $('[data-answer="deny"]').click();
      await soon(() => $$(".agent-reply").length === 2);
      await rep("a no leaves it alone and takes the buttons away", /left it alone/.test($$(".agent-reply")[1].textContent) && !$("[data-answer]") && /Not allowed/.test($(".agent-ask").textContent));
      await idle();
      say("slow job");
      await soon(() => /Running/.test(state()));
      await rep("the orb turns while it works", !$("#agent-orb").hidden && $("#agent-orb canvas").width > 10 && $("#agent-send").hidden);
      $("#agent-stop").click();
      await idle();
      await rep("Stop stops it", /Stopped\./.test($("#agent-log").textContent) && !$("#agent-send").hidden, state());
      $("#agent-new").click();
      await rep("a new chat starts empty", !$("#agent-log").children.length && !$("#agent-start").hidden);
      say("restart jellyfin again");
      await soon(() => $(".agent-ask"));
      $('[data-answer="once"]').click();
      await soon(() => /is back/.test($("#agent-log").textContent));
      await rep("a yes runs it", /is back/.test($("#agent-log").textContent) && /Allowed once/.test($(".agent-ask").textContent));
      await idle();
      say("restart jellyfin once more");
      await soon(() => $("[data-answer]"));
      await wait(300);
      const [yes, no] = $$("[data-answer]").map((b) => b.getBoundingClientRect());
      await rep("both answers are on screen, the same height", yes.bottom <= innerHeight && yes.top >= 0 && Math.abs(yes.height - no.height) < 1 && yes.height >= 40, `${yes.top}-${yes.bottom} of ${innerHeight}, ${yes.height}/${no.height}`);
      const real = window.fetch, refuse = (status) => { window.fetch = async () => new Response('{"error":"Refused for the check."}', { status }); };
      const last = () => $$(".agent-ask").pop();
      refuse(502);
      $('[data-answer="once"]').click();
      await soon(() => /Refused for the check/.test($("#agent-log").textContent));
      await rep("an answer that got lost can be given again", $$("[data-answer]:not([disabled])").length === 2, last().textContent);
      refuse(409);
      $('[data-answer="once"]').click();
      await soon(() => !$("[data-answer]"));
      window.fetch = real;
      await rep("a question that no longer waits closes, and claims no answer", !$("[data-answer]") && /No longer waiting/.test(last().textContent) && !/Allowed once/.test(last().textContent), last().textContent);
      await rep("no errors on the agent page", errors.length === 0, errors.join("; "));
      await wait(900);
      await send("done", {});
      return;
    }
    // The night theme, for the dark screenshots.
    if (MODE === "night") { $('.theme[data-theme="th-night"]').click(); await wait(1200); }
    const STILL = { apps: "#apps", app: "#app/immich", store: "#store", files: "#files", terminal: "#terminal", settings: "#settings" };
    if (STILL[MODE]) { location.hash = STILL[MODE]; await wait(MODE === "terminal" || MODE === "app" ? 3500 : 1200); }
    // Long enough for two history buckets, so the chart has something to draw.
    if (MODE === "history") { await wait(78000); }
    if (MODE !== "probe") { await send("done", {}); return; }
    const visible = (el) => el.getClientRects().length > 0;

    await rep("page loads without errors", errors.length === 0, errors.join("; "));
    await rep("headline tells the story", /napping|humming|to look at/.test($("#headline").textContent), $("#headline").textContent);
    const hidden = $$("[data-enter]").filter((e) => visible(e) && Number(getComputedStyle(e).opacity) < 0.99);
    await rep("entrance has finished and everything is visible", hidden.length === 0, `${hidden.length} still faded`);
    await rep("live numbers are filled in", parseFloat($("#mem-num").textContent) > 0 && $("#host").textContent.length > 0 && $$("#mem-bar i.on").length > 0 && $$("#cpu-dial .on").length > 0 && $$("#cores rect").length >= 10 && /^M2\.0/.test($("#sto-bar path").getAttribute("d")), `mem ${$("#mem-num").textContent} host ${$("#host").textContent}`);
    await rep("icons are drawn", $$("[data-icon] svg").length >= 11, $$("[data-icon] svg").length);
    const canvas = $("#mascot canvas");
    const cover = canvas ? mascotCover() : 0;
    await rep("the mascot is painted: a body that fills much of its canvas", canvas && cover > 0.25 && cover < 0.9, cover.toFixed(2));
    await rep("in the theme's colour", canvas && mascotColour() === "255,90,31", canvas && mascotColour());
    const sharp = canvas && canvas.width === Math.min(320, Math.round(canvas.getBoundingClientRect().width * devicePixelRatio));
    await rep("its canvas matches its drawn size", sharp && canvas.clientWidth === 190, canvas && `${canvas.width}px for ${canvas.clientWidth} CSS px`);
    await rep("it is a labelled button", $("#mascot").tagName === "BUTTON" && $("#mascot").getAttribute("aria-label") === "Poke the mascot");
    const lively = new Set(await sample(1500, mascotPrint));
    await rep("it moves on the home page", lively.size > 3, lively.size);

    // The rail opens pages; it does not scroll one long page.
    await rep("home shows the overview only", visible($(".hero")) && !visible($("#grid")) && !visible($("#disks")));
    $('.nav[href="#apps"]').click();
    await wait(900);
    const away = new Set(await sample(800, mascotPrint));
    await rep("and rests while another page shows", away.size === 1, away.size);
    const faded = $$("#grid .tile").filter((t) => Number(getComputedStyle(t).opacity) < 0.99);
    await rep("Apps in the rail opens the apps page", visible($("#grid")) && !visible($(".hero")) && $('.nav[href="#apps"]').classList.contains("on") && !$('.nav[href="#home"]').classList.contains("on") && scrollY === 0);
    await rep("eight app tiles, all brought in", $$("#grid .tile").length === 8 && faded.length === 0, `${$$("#grid .tile").length} tiles, ${faded.length} faded`);
    $('.nav[href="#storage"]').click();
    await wait(500);
    await rep("Storage opens the disks page", visible($("#disks")) && !visible($("#grid")) && $$(".disk").length > 0, `${$$(".disk").length} disks`);
    history.back();
    await wait(500);
    await rep("Back returns to the previous page", visible($("#grid")) && location.hash === "#apps", location.hash);

    // A switch: the knob is a spring from 18px to 0.
    const jelly = tileOf("Jellyfin");
    $(".switch", jelly).click();
    let xs = await sample(900, () => knobX(jelly));
    await rep("switch knob springs to off", Math.abs(xs[xs.length - 1]) < 0.3 && xs[0] > 15, round(xs.filter((_, i) => i % 4 === 0)));
    await rep("switch knob moves smoothly", maxStep(xs) < 7 && xs.length > 30, `largest frame step ${maxStep(xs).toFixed(2)}px over ${xs.length} frames`);
    await rep("switch state and label follow", $(".switch", jelly).getAttribute("aria-checked") === "false" && $(".tile-sub", jelly).textContent === "Stopped");
    await rep("toast says what happened", $("#toast-text").textContent === "Jellyfin stopped" && Number($("#toast").style.opacity) > 0.9, $("#toast-text").textContent);
    await wait(300);
    await rep("server confirms in both activity lists", /Jellyfin stopped/.test($("#events").textContent) && /Jellyfin stopped/.test($("#events-recent").textContent), $("#events").textContent.slice(0, 60));

    // Undo from the toast sends it back.
    $("#toast-btn").click();
    await wait(900);
    await rep("undo restarts the app", $(".switch", jelly).getAttribute("aria-checked") === "true" && Math.abs(knobX(jelly) - 18) < 0.5, knobX(jelly));

    // Reversed mid-flight: the knob must turn around, not jump.
    $(".switch", jelly).click();
    // Click again once it is part of the way there. Waiting for a position,
    // not a time, keeps this true on a slow or busy machine.
    const first = [];
    while (first.length < 60 && (first.length === 0 || first[first.length - 1] > 13)) {
      await new Promise(requestAnimationFrame);
      first.push(knobX(jelly));
    }
    $(".switch", jelly).click();
    const second = await sample(900, () => knobX(jelly));
    xs = first.concat(second);
    const lowest = Math.min(...xs);
    await rep("interrupted switch reverses without a jump", maxStep(xs) < 7 && lowest > 1 && lowest < 17.5 && Math.abs(xs[xs.length - 1] - 18) < 0.3, `lowest ${lowest.toFixed(1)}px, largest step ${maxStep(xs).toFixed(2)}px`);

    // Off and on twice is two lines with a count, not four.
    await wait(400);
    const lines = $$("#events .event").map((e) => e.textContent).filter((t) => /Jellyfin (stopped|started)/.test(t));
    await rep("the same news twice is one line with a count", lines.length === 2 && lines.every((t) => /2 times/.test(t)), lines.join(" | "));

    // Hover: the avatar turns a quarter and its outline morphs.
    const immich = tileOf("Immich");
    const outline = $("polygon", immich);
    const rest = outline.getAttribute("points");
    immich.dispatchEvent(new PointerEvent("pointerenter", { pointerType: "mouse" }));
    let turns = await sample(800, () => turn(immich));
    const peak = Math.max(...turns);
    await rep("hovered avatar turns to 90 degrees with a little overshoot", Math.abs(turns[turns.length - 1] - 90) < 1 && peak > 90.5 && peak < 112, `peak ${peak.toFixed(1)}, ends ${turns[turns.length - 1].toFixed(1)}`);
    await rep("hovered avatar outline has morphed", outline.getAttribute("points") !== rest);
    await rep("avatar letters stay upright", Math.abs(num($("b", immich).style.transform, /rotate\(([-\d.]+)deg/) + 90) < 1);
    immich.dispatchEvent(new PointerEvent("pointerleave", { pointerType: "mouse" }));
    turns = await sample(800, () => turn(immich));
    await rep("avatar returns to rest", Math.abs(turns[turns.length - 1]) < 1 && outline.getAttribute("points") === rest, turns[turns.length - 1].toFixed(2));

    // Filter chips.
    const media = $$(".filter").find((c) => c.textContent === "Media");
    media.click();
    await wait(700);
    const shown = $$("#grid .tile").filter((t) => !t.hidden);
    await rep("filter shows only that category", shown.length === 3 && media.getAttribute("aria-pressed") === "true" && shown.every((t) => Number(getComputedStyle(t).opacity) > 0.99), `${shown.length} shown`);
    $$(".filter").find((c) => c.textContent === "All").click();
    await wait(600);

    // Back home for the mascot.
    $('.nav[href="#home"]').click();
    await wait(700);
    await rep("Home returns to the overview", visible($(".hero")) && !visible($("#grid")));

    // Poke: a happy moment, then it settles again.
    const calm = mascotPrint();
    $("#mascot").click();
    await wait(700);
    await rep("poking the mascot changes its face", mascotPrint() !== calm);
    await wait(2200);
    await rep("and after it the mascot is still drawn in the theme's colour", mascotColour() === "255,90,31" && mascotCover() > 0.25, mascotColour());

    // Theme.
    $('.theme[data-theme="th-grape"]').click();
    await rep("theme switches at once", document.documentElement.classList.contains("th-grape") && getComputedStyle(document.body).backgroundColor === "rgb(253, 247, 255)", getComputedStyle(document.body).backgroundColor);
    $('.theme[data-theme="th-lagoon"]').click();


    // ---- One app's page -------------------------------------------------------
    const until = async (test, ms = 8000) => {
      const end = performance.now() + ms;
      while (performance.now() < end) { if (test()) return true; await wait(100); }
      return false;
    };
    const toast = () => $("#toast-text").textContent;
    $('.nav[href="#apps"]').click();
    await wait(500);
    const jellyOpen = $(".tile-open", tileOf("Jellyfin"));
    await rep("an app tile's open link uses its port", jellyOpen && !jellyOpen.hidden && jellyOpen.href === `http://${location.hostname}:8096/`, jellyOpen && jellyOpen.href);
    $(".tile-name", tileOf("Immich")).click();
    await until(() => visible($(".app-hero")) && $("#app-logs").textContent.length > 0);
    await rep("an app's name opens its page", location.hash === "#app/immich" && $("#app-name").textContent === "Immich" && /2 containers/.test($("#app-sub").textContent), $("#app-sub").textContent);
    await rep("the app page opens on the same host and port", !$("#app-open").hidden && $("#app-open").href === `http://${location.hostname}:2283/`, $("#app-open").href);
    await rep("the app page stays under Apps in the rail", $('.nav[href="#apps"]').classList.contains("on"));
    await rep("its containers are described", $$("#app-containers .container").length === 2 && /postgres:16/.test($("#app-containers").textContent) && /2283 to 2283\/tcp/.test($("#app-containers").textContent));
    await rep("secrets are masked on the page", /POSTGRES_PASSWORD/.test($("#app-containers").textContent) && !/not-a-real-secret/.test($("#app-containers").textContent));
    await rep("logs are streaming in", /immich-server-1 \| /.test($("#app-logs").textContent), $("#app-logs").textContent.slice(0, 70));
    const before = $("#app-logs").textContent.length;
    await wait(2600);
    await rep("new log lines keep arriving", $("#app-logs").textContent.length > before);
    await rep("per-app CPU and memory are shown", parseFloat($("#app-mem").textContent) > 0, `${$("#app-cpu").textContent}% / ${$("#app-mem").textContent} ${$("#app-mem-unit").textContent}`);
    const acts = () => $$("#app-actions [data-act]").map((b) => b.dataset.act).join(",");
    await rep("only fitting actions are offered", acts() === "restart,pin,terminal", acts());
    $('[data-act="pin"]').click();
    await until(() => /Unpin/.test($("#app-actions").textContent));
    $("#app-switch").click();
    xs = await sample(900, () => num($("#app-knob").style.transform, /translateX\(([-\d.]+)px/));
    await rep("the app page's switch is a spring too", xs[0] > 15 && Math.abs(xs[xs.length - 1]) < 0.4 && maxStep(xs) < 7, round(xs.filter((_, i) => i % 6 === 0)));
    await until(() => /Stopped/.test($("#app-sub").textContent));
    await rep("stopping a stack from its page", /Stopped/.test($("#app-sub").textContent) && acts() === "pin", acts());
    $("#app-switch").click();
    await until(() => /Running/.test($("#app-sub").textContent));
    $(".back").click();
    await wait(500);
    $('.nav[href="#home"]').click();
    await wait(600);
    await rep("a pinned app shows on Home", $$("#pinned .pin").length === 1 && /Immich/.test($("#pinned").textContent) && !$("#pinned").hidden);

    // ---- Updates ----------------------------------------------------------------
    location.hash = "#settings";
    await wait(500);
    $("#check-updates").click();
    location.hash = "#home";
    await until(() => !$(".badge", tileOf("Pi-hole")).hidden, 20000);
    await rep("Home does not offer an update Hearth cannot do", $("#update-all").hidden);
    location.hash = "#apps";
    await wait(500);
    await rep("apps with an update carry a badge", !$(".badge", tileOf("Pi-hole")).hidden && $(".badge", tileOf("Jellyfin")).hidden);
    location.hash = "#app/pihole";
    await until(() => /newer version/.test($("#app-sub").textContent));
    await rep("the page of an app made by hand says how to update it", /not created with Compose/.test($("#app-sub").textContent) && !/update/.test(acts()), $("#app-sub").textContent);

    // ---- Store: install, edit, remove ---------------------------------------------
    location.hash = "#store";
    await until(() => $$("#store-grid .tile").length === 12);
    await rep("the store lists the catalog", $$("#store-grid .tile").length === 12 && $$("#store-filters .filter").length === 5, `${$$("#store-grid .tile").length} apps`);
    $$("#store-filters .filter").find((c) => c.textContent === "Tools").click();
    await wait(200);
    await rep("the store filters by category", $$("#store-grid .tile").length === 2, $$("#store-grid .tile").map((t) => $(".tile-name", t).textContent).join(","));
    $('[data-filter="All"]', $("#store-filters")).click();
    const search = (text) => { $("#store-search").value = text; $("#store-search").dispatchEvent(new Event("input")); };
    search("photo zzz");
    await wait(100);
    await rep("a search with no match says so", !$("#store-empty").hidden && $$("#store-grid .tile").length === 0 && /No apps match/.test($("#store-empty").textContent));
    search("uptime");
    await wait(100);
    await rep("the store narrows as you type", $$("#store-grid .tile").length === 1 && $("#store-empty").getClientRects().length === 0 && /Showing 1 of/.test($("#store-count").textContent), $("#store-count").textContent);
    // The card is one large link: what is under the pointer near its corner.
    const kuma = $("#store-grid .tile").getBoundingClientRect();
    document.elementFromPoint(kuma.right - 12, kuma.bottom - 12).click();
    await until(() => !$("#offer-setup").hidden && $("#offer-name").textContent === "Uptime Kuma");
    await rep("a click on a card opens the app's page before it is installed", location.hash === "#store/uptimekuma" && !$("#offer-setup").hidden && $("#offer-about").textContent.length > 40 && /louislam\/uptime-kuma/.test($("#offer-facts").textContent), `${location.hash} ${$("#offer-facts").textContent}`);
    await rep("it is under Store in the rail", $('a.nav[href="#store"]').classList.contains("on"));
    const field = (name) => $$(".setting").find((s) => $("label", s).textContent.includes(name));
    const type = (input, text) => { input.value = text; input.dispatchEvent(new Event("input", { bubbles: true })); };
    const [webPort, folder] = [field("web page"), field("/app/data")];
    await rep("its port and folder are fields", $("input", webPort).value === "3001" && $("input", folder).value === "./data" && /Will be created/.test(folder.textContent), $("#offer-fields").textContent);
    type($("input", webPort), "8096");
    await until(() => webPort.classList.contains("wrong"));
    await rep("a port that is taken is said while typing", /in use by Jellyfin/.test(webPort.textContent) && !$("#offer-wrong").hidden, webPort.textContent);
    $('[data-offer="instead"]', webPort).click();
    await until(() => !webPort.classList.contains("wrong"));
    await rep("and the free one offered is one press away", $("input", webPort).value === "8097" && $("#offer-wrong").hidden && field("web page") === webPort, $("input", webPort).value);
    $('[data-offer="file"]').click();
    await until(() => /8097/.test($("#offer-text").value));
    await rep("the compose file has the change", /"8097:3001"/.test($("#offer-text").value) && visible($("#offer-text")) && !visible($("#offer-fields")), $("#offer-text").value.slice(0, 200));
    type($("#offer-text"), $("#offer-text").value.replace("8097:", "8098:"));
    $('[data-offer="fields"]').click();
    await until(() => $("#setting-0").value === "8098");
    await rep("and a change in the file shows in the fields", $("#setting-0").value === "8098", $("#setting-0").value);
    $('[data-offer="reset"]').click();
    await until(() => $("#setting-0").value === "3001");
    await rep("Reset goes back to the store's file", $("#setting-0").value === "3001" && !visible($('[data-offer="reset"]')), $("#setting-0").value);
    if (MODE === "probe") {
      $('.app-hero [data-offer="install"]').click();
      await until(() => /Installing Uptime Kuma/.test($("#jobs").textContent));
      await rep("the install shows as a running job", /Installing Uptime Kuma/.test($("#jobs").textContent) && /Running/.test($("#jobs").textContent));
      $("[data-job-hide]").click();
      await wait(100);
      const tucked = $("#jobs-more").textContent;
      await rep("a running job can be hidden behind a small button", !$("#jobs .job") && visible($("#jobs-more")) && /1 job running/.test(tucked), tucked);
      $("#jobs-more").click();
      await wait(50);
      await rep("and brought back", /Installing Uptime Kuma/.test($("#jobs").textContent), $("#jobs").textContent.slice(0, 60));
      const toggle = $("[data-job-toggle]"), firstLine = $("#jobs .job-line").textContent;
      await until(() => $("#jobs .job-line").textContent !== firstLine);
      await rep("a new output line keeps the same buttons", $("#jobs .job-line").textContent !== firstLine && $("[data-job-toggle]") === toggle, `${firstLine} -> ${$("#jobs .job-line").textContent}`);
      $("[data-job-toggle]").click();
      await until(() => /Done/.test($("#jobs").textContent), 15000);
      await rep("the job's own output is one click away", /compose .*up --detach/.test($("#jobs pre").textContent) && /Started/.test($("#jobs pre").textContent), $("#jobs pre").textContent.slice(0, 60));
      await until(() => !$("#offer-app").hidden);
      await rep("the store's page of an installed app leads to the app", !$("#offer-app").hidden && $("#offer-app").getAttribute("href") === "#app/uptimekuma" && $("#offer-setup").hidden);
      $('.page[data-page="offer"] .back').click();
      await until(() => /Installed/.test($("#store-grid").textContent));
      await rep("the store marks it installed", /Installed/.test($("#store-grid").textContent));
      await until(() => tileOf("Uptime Kuma"));
      location.hash = "#app/uptimekuma";
      await until(() => $("#app-name").textContent === "Uptime Kuma" && /Running/.test($("#app-sub").textContent) && /edit/.test(acts()));
      await rep("the installed app has its page, icon and managed actions", acts() === "restart,pin,terminal,edit,clone,backup,remove" && !!$("#app-avatar img"), `${acts()} | ${$("#app-name").textContent} | ${$("#app-sub").textContent}`);
      $('[data-act="edit"]').click();
      await until(() => $("#sheet").open);
      if (!$("#sheet-compose")) await rep("the edit sheet opened", false, `${location.hash} ${$("#sheet").open} ${$("#sheet-title").textContent} toast ${toast()}`);
      await rep("its compose file opens in the editor", /3001:3001/.test($("#sheet-compose").value) && /stacks\/uptimekuma\/compose.yaml/.test($("#sheet-body").textContent));
      $("#sheet-compose").value = $("#sheet-compose").value.replace('"3001:3001"', '"3002:3001"');
      $("#sheet-ok").click();
      await until(() => /3002 to 3001/.test($("#app-containers").textContent), 15000);
      await rep("saving the compose file applies it", /3002 to 3001/.test($("#app-containers").textContent));
      await wait(600);
      $('[data-act="remove"]').click();
      await until(() => $("#sheet").open);
      await rep("removing asks first, and data is kept unless ticked", /Remove Uptime Kuma\?/.test($("#sheet-title").textContent) && !$("#sheet-delete-data").checked);
      $("#sheet-ok").click();
      await until(() => location.hash === "#apps", 15000);
      await rep("after removal the page returns to Apps and the tile is gone", location.hash === "#apps" && !tileOf("Uptime Kuma"), `${location.hash} tile:${!!tileOf("Uptime Kuma")} sub:${$("#app-sub").textContent} toast:${toast()} sheet:${$("#sheet").open} jobs:${$("#jobs").textContent.slice(0, 160)} events:${$("#events").textContent.slice(0, 120)}`);
    }

    // ---- Custom install: a pasted run line is shown as compose first ---------------
    location.hash = "#store";
    await until(() => !$("#store-custom").closest(".page").hidden);
    $("#store-custom").click();
    await until(() => $("#sheet").open && $("#sheet-title").textContent === "Custom install");
    $("#sheet-compose").value = "docker run -d --name whoami -p 8000:80 traefik/whoami";
    $("#sheet-ok").click();
    await until(() => $("#sheet").open && $("#sheet-title").textContent === "Install whoami");
    await rep("a pasted run line is previewed as a compose file", /image: traefik\/whoami/.test($("#sheet-compose").value) && /8000:80/.test($("#sheet-compose").value), $("#sheet-title").textContent);
    const [ok, cancel] = ["#sheet-ok", "#sheet-cancel"].map((s) => $(s).getBoundingClientRect());
    await rep("the accept button is as large as Cancel", Math.abs(ok.width - cancel.width) < 1 && Math.abs(ok.height - cancel.height) < 1 && ok.height >= 40, `${ok.width}x${ok.height} and ${cancel.width}x${cancel.height}`);
    $("#sheet").close("cancel");

    // ---- Files -------------------------------------------------------------------
    location.hash = "#files";
    await until(() => $$("#files-list .file").length === 2);
    await rep("the shared folder is listed, folders first", $$("#files-list [data-pick]").map((a) => a.dataset.pick).join(",") === "photos,readme.txt");
    $("#files-mkdir").click();
    await until(() => $("#sheet").open);
    $("#sheet-input").value = "backups";
    $("#sheet-ok").click();
    await until(() => $$("#files-list .file").length === 3);
    await rep("a folder is created from the page", /backups/.test($("#files-list").textContent));
    $("#files-list a").click();
    await until(() => location.hash === "#files/backups" && !$("#files-empty").hidden);
    await rep("folders open, with a trail back", $$("#files-crumbs a").length === 2 && !$("#files-empty").hidden, location.hash);
    history.back();
    await until(() => $$("#files-list .file").length === 3);
    $('[data-delete="backups"]').click();
    await until(() => $("#sheet").open);
    $("#sheet-ok").click();
    await until(() => $$("#files-list .file").length === 2);
    await rep("a folder is deleted after confirming", $$("#files-list .file").length === 2);

    // A text file opens in the editor and saves.
    const textOf = async () => (await (await fetch("/api/files/text?path=readme.txt")).json()).text;
    $('[data-open="readme.txt"]').click();
    await until(() => $("#sheet").open && !!$("#sheet-text"));
    $("#sheet-text").value = "edited from the page";
    $("#sheet-ok").click();
    await wait(600);
    await rep("a text file is edited and saved", (await textOf()) === "edited from the page");

    // Ticking a name shows what can be done with it.
    $('[data-pick="readme.txt"]').click();
    await until(() => !$("#files-acts").hidden);
    await rep("ticking a name shows the selection bar", $("#files-picked-count").textContent === "1 selected", $("#files-picked-count").textContent);
    $('#files-picked [data-op="clear"]').click();
    await until(() => $("#files-acts").hidden);

    // A name search lists matches from below the folder.
    $("#files-search").value = "READ";
    $("#files-find").requestSubmit();
    await until(() => $$("#files-list .file").length === 1);
    await rep("a name search finds the file", /readme\.txt/.test($("#files-list").textContent));
    $("#files-search").value = "";
    $("#files-find").requestSubmit();
    await until(() => $$("#files-list .file").length === 2);

    // A search that is cleared while it still runs does not come back.
    const fetched = window.fetch;
    window.fetch = async (...args) => { if (/files\/search/.test(args[0].url || args[0])) await wait(600); return fetched(...args); };
    $("#files-search").value = "READ";
    $("#files-find").requestSubmit();
    await wait(100);
    $("#files-clear").click();
    await wait(1200);
    window.fetch = fetched;
    await rep("a search that was cleared does not come back", $$("#files-list .file").length === 2 && !$("#files-picked").hidden, `${$$("#files-list .file").length} rows`);

    // A share link works without a login, and revoking it ends it.
    $('[data-share="readme.txt"]').click();
    await until(() => $("#sheet").open && !!$("#share-days"));
    $("#sheet-ok").click();
    await until(() => !!$("#share-url"));
    const link = $("#share-url").value;
    const shared = await fetch(link, { credentials: "omit" });
    await rep("a share link downloads without a login", shared.ok && (await shared.text()) === "edited from the page", link);
    $("#sheet").close("cancel");
    $("#files-links").click();
    await until(() => $("#sheet").open && $$("[data-revoke]").length === 1);
    $("[data-revoke]").click();
    await until(() => $$("[data-revoke]").length === 0);
    await rep("a revoked link stops working", (await fetch(link, { credentials: "omit" })).status === 404);
    $("#sheet").close("cancel");

    // ---- Terminal ------------------------------------------------------------------
    location.hash = "#terminal";
    await until(() => !!$("#term .xterm-rows") && /\S/.test($("#term .xterm-rows").textContent), 10000);
    await rep("the terminal shows a shell prompt", !!$("#term .xterm") && /\S/.test($("#term .xterm-rows").textContent), ($("#term .xterm-rows") || {}).textContent);
    await rep("running containers can be chosen", $$("#term-target option").length >= 9, $$("#term-target option").length);

    // ---- Settings -------------------------------------------------------------------
    location.hash = "#settings";
    await wait(500);
    $("#notify-url").value = "ftp://example.org/topic";
    $("#notify-form").requestSubmit();
    $('[data-power="restart"]').click();
    await wait(900);
    await rep("news waits while a sheet is open", $("#sheet").open && !/https:\/\//.test(toast()), toast());
    $("#sheet").close("cancel");
    await until(() => /https:\/\//.test(toast()));
    await rep("a bad notification address is explained", /https:\/\//.test(toast()), toast());
    await rep("settings say what is switched on", /The terminal is on/.test($("#about-text").textContent) && /simulated/.test($("#about-text").textContent) && !$("#power-actions").hidden, $("#about-text").textContent);
    $('[data-power="restart"]').click();
    await until(() => $("#sheet").open);
    await rep("power asks before acting", /Restart the server\?/.test($("#sheet-title").textContent));
    $("#sheet").close("cancel");

    // ---- Go-to palette ----------------------------------------------------------------
    const palette = () => dispatchEvent(new KeyboardEvent("keydown", { key: "k", ctrlKey: true }));
    palette();
    await wait(200);
    $("#palette-input").dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowUp" }));
    const reached = $("#palette-list").scrollTop;
    $("#palette").close();
    palette();
    await wait(200);
    await rep("the palette opens at its first row, wherever it was left", reached > 0 && $("#palette-list").scrollTop === 0 && $("#palette-list .pal").getAttribute("aria-selected") === "true", `${reached} then ${$("#palette-list").scrollTop}`);
    $("#palette-input").value = "imm";
    $("#palette-input").dispatchEvent(new Event("input"));
    await wait(100);
    await rep("Ctrl+K finds apps by name", $("#palette").open && $$("#palette-list .pal").length === 1 && /Immich/.test($("#palette-list").textContent), $("#palette-list").textContent);
    $("#palette-input").dispatchEvent(new KeyboardEvent("keydown", { key: "Enter" }));
    await wait(400);
    await rep("Enter goes there", location.hash === "#app/immich" && !$("#palette").open, location.hash);

    // ---- History ---------------------------------------------------------------------
    location.hash = "#home";
    await wait(1500);
    const charted = !!$("#hist-chart svg path") && !$("#hist-chart").hidden;
    await rep("history is charted once there is some, and says so until then", charted || !$("#hist-empty").hidden, charted ? "charted" : $("#hist-empty").textContent);
    $('[data-metric="mem"]').click();
    await wait(300);
    await rep("the chart switches metric", $('[data-metric="mem"]').getAttribute("aria-pressed") === "true" && $('[data-metric="cpu"]').getAttribute("aria-pressed") === "false");

    // Log out and back in.
    $("#logout").click();
    await wait(900);
    await rep("logging out returns to the login screen", gateVisible() && $("#gate-title").textContent === "Welcome back." && $("#shell").hidden, $("#gate-title").textContent);
    $("#gate-password").value = "not the password";
    $("#gate-form").requestSubmit();
    const nudges = await sample(1500, () => num($("#gate-form").style.translate, /([-\d.]+)px/));
    await rep("a wrong password is refused and the card flinches", gateVisible() && /do not match/.test($("#gate-error").textContent) && Math.max(...nudges) > 2 && Math.abs(nudges[nudges.length - 1]) < 0.3, `${$("#gate-error").textContent} peak ${Math.max(...nudges).toFixed(1)}px`);
    await submit("correct horse battery");
    await wait(1500);
    await rep("the right password logs back in with live data", !gateVisible() && $$("#grid .tile").length === 8 && parseFloat($("#mem-num").textContent) > 0);

    // Leave something on screen for the screenshot: a hover and a stopped app.
    $('.nav[href="#apps"]').click();
    await wait(600);
    tileOf("Nextcloud").dispatchEvent(new PointerEvent("pointerenter", { pointerType: "mouse" }));
    $(".switch", tileOf("Pi-hole")).click();
    await wait(900);
    await rep("no errors during interaction", errors.length === 0, errors.join("; "));
    await send("done", {});
  };
  main().catch(async (error) => {
    await rep("the probe ran to the end", false, `${error} ${(error && error.stack || "").split("\n")[1] || ""}`);
    await send("done", {});
  });
})();
</script>
"""


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def wait_for(port, seconds=20):
    """Waits until the server answers on the port."""
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        with socket.socket() as s:
            if s.connect_ex(("127.0.0.1", port)) == 0:
                return
        time.sleep(0.1)


class Reports(http.server.BaseHTTPRequestHandler):
    results = []
    done = threading.Event()

    def log_message(self, *args):
        pass

    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("Content-Length") or 0))
        if self.path == "/report":
            Reports.results.append(json.loads(body))
        elif self.path == "/done":
            Reports.done.set()
        self.send_response(204)
        self.end_headers()

    def do_GET(self):
        # The page's load event waits on this image, and Firefox takes its
        # screenshot at load, so holding it open times the screenshot.
        Reports.done.wait(timeout=170)
        time.sleep(0.2)
        self.send_response(200)
        self.send_header("Content-Type", "image/gif")
        self.end_headers()
        self.wfile.write(b"GIF89a\x01\x00\x01\x00\x00\x00\x00;")


def run(mode, size, args, report_port, out):
    Reports.done.clear()
    port = free_port()
    with tempfile.TemporaryDirectory() as tmp:
        web = os.path.join(tmp, "web")
        shutil.copytree(os.path.join(ROOT, "web"), web)
        index = os.path.join(web, "index.html")
        with open(index, encoding="utf-8") as f:
            html = f.read()
        probe = PROBE.replace("__REPORT__", str(report_port)).replace("__MODE__", mode)
        with open(index, "w", encoding="utf-8") as f:
            f.write(html.replace("</body>", probe + "</body>"))
        files = os.path.join(tmp, "shared")
        os.makedirs(os.path.join(files, "photos"))
        with open(os.path.join(files, "readme.txt"), "w") as f:
            f.write("hello from the shared folder\n")
        # App names ask a helper that is not there, which only adds an event.
        names = ["--app-domain", "box.test"] if mode == "names" else []
        hermes = None
        if mode == "agent":
            hermes_port, key = free_port(), os.path.join(tmp, "agent.key")
            with open(key, "w") as f:
                f.write("test-key\n")
            hermes = subprocess.Popen([sys.executable, os.path.join(ROOT, "scripts", "fake-hermes.py"),
                                       str(hermes_port), "test-key"], stdout=subprocess.DEVNULL)
            names += ["--agent-url", f"http://127.0.0.1:{hermes_port}", "--agent-key-file", key]
        server = subprocess.Popen(
            [args.hearthd, "--demo", "--bind", f"127.0.0.1:{port}", "--web", web,
             "--data", os.path.join(tmp, "data"), "--catalog", os.path.join(ROOT, "catalog"),
             "--files", files, "--allow-terminal", "--allow-power"] + names,
            stderr=open(os.path.join(out, f"hearthd-{mode}-{size[0]}.log"), "w"),
            env=dict(os.environ, HEARTH_PRIV_SOCKET=os.path.join(tmp, "no-helper.sock")),
        )
        try:
            wait_for(port)
            profile = os.path.join(tmp, "profile")
            os.makedirs(profile)
            shot = os.path.join(out, f"{mode}-{size[0]}.png")
            subprocess.run(
                [args.firefox, "--headless", "--no-remote", "--profile", profile,
                 f"--window-size={size[0]},{size[1]}", "--screenshot", shot, f"http://127.0.0.1:{port}/"],
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=200, check=False,
            )
            # The modes that only take a picture report nothing else.
            if not Reports.done.is_set():
                Reports.results.append({"name": f"the {mode} page ran to the end", "ok": False, "detail": f"{size[0]} px"})
            return shot if os.path.exists(shot) else None
        finally:
            server.terminate()
            server.wait()
            if hermes:
                hermes.terminate()
                hermes.wait()


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    target = os.environ.get("CARGO_TARGET_DIR", os.path.join(ROOT, "target"))
    parser.add_argument("--hearthd", default=os.path.join(target, "debug", "hearthd"))
    parser.add_argument("--firefox", default=shutil.which("firefox") or "firefox")
    parser.add_argument("--out", default=os.path.join(tempfile.gettempdir(), "hearth-check"))
    parser.add_argument("--only", help="run just this mode: probe, still, night, history, apps, app, store, files, terminal, settings, gate, names or agent")
    args = parser.parse_args()
    if not os.path.exists(args.hearthd):
        sys.exit(f"check-web: {args.hearthd} is missing; run cargo build -p hearthd, or pass --hearthd")
    if not os.path.exists(os.path.join(ROOT, "web", "pkg", "hearth_web.js")):
        sys.exit("check-web: web/pkg is missing; run sh scripts/build-web.sh")
    os.makedirs(args.out, exist_ok=True)

    report_port = free_port()
    reports = http.server.ThreadingHTTPServer(("127.0.0.1", report_port), Reports)
    threading.Thread(target=reports.serve_forever, daemon=True).start()

    plan = [
        ("probe", (1360, 1100)),
        ("still", (1360, 1100)),
        ("history", (1360, 1100)),
        ("still", (400, 900)),
        ("night", (1360, 1100)),
        ("night", (400, 900)),
        ("apps", (1360, 1100)),
        ("app", (1360, 1300)),
        ("store", (1360, 1100)),
        ("files", (1360, 700)),
        ("terminal", (1360, 800)),
        ("settings", (1360, 1300)),
        ("gate", (1360, 900)),
        ("names", (1360, 1100)),
        ("agent", (1360, 1000)),
        ("agent", (400, 900)),
    ]
    shots = [run(mode, size, args, report_port, args.out) for mode, size in plan if args.only in (None, mode)]
    if not shots:
        sys.exit(f"check-web: there is no mode called {args.only}")
    failed = 0
    for r in Reports.results:
        failed += not r["ok"]
        print(("ok    " if r["ok"] else "FAIL  ") + r["name"] + (f"  [{r['detail']}]" if r["detail"] else ""))
    for shot in shots:
        print("screenshot", shot or "missing")
        failed += shot is None
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
