#!/usr/bin/env node
// Takes the screenshots in docs/screenshots from the real pages, running
// hearthd and beacond in demo mode so nothing real is touched.
//
// Usage, from the project root, after `sh scripts/build-web.sh` and
// `cargo build --release -p hearthd -p fake-docker -p beacond`:
//
//     node scripts/screenshots.mjs [--out DIR]
//
// Needs Node and Playwright with Chromium (`npm install playwright` and
// `npx playwright install chromium`, or a machine that already has them).

import { spawn } from "node:child_process";
import { mkdtempSync, mkdirSync, rmSync } from "node:fs";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { createRequire } from "node:module";

const require = createRequire(import.meta.url);
const { chromium } = require("playwright");

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const outFlag = process.argv.indexOf("--out");
const out = outFlag > 0 ? resolve(process.argv[outFlag + 1]) : join(root, "docs", "screenshots");
const PASSWORD = "screenshots-only";

// Each server, and the pages to capture: [file name, hash, what to wait for].
const SERVERS = [
  {
    name: "hearth",
    bin: "hearthd",
    web: "web",
    pages: [
      ["home", "#home", "#grid .tile"],
      ["apps", "#apps", "#apps-grid .tile, #grid .tile"],
      ["app", "#app/jellyfin", "#app-name"],
      ["store", "#store", "#store-grid .tile"],
      ["storage", "#storage", "#disks"],
    ],
  },
  {
    name: "beacon",
    bin: "beacond",
    web: "web-net",
    pages: [
      ["overview", "#overview", "[data-page=overview]"],
      ["devices", "#devices", "[data-page=devices]"],
      ["firewall", "#firewall", "[data-page=firewall]"],
      ["settings", "#settings", "[data-page=settings]"],
    ],
  },
];
// Each run: its file suffix, the browser it uses, and which pages it takes.
// Every page in the light theme, the first page again in Night (the dark
// theme), and the first page on a phone.
const RUNS = [
  { suffix: "", options: { viewport: { width: 1280, height: 860 }, deviceScaleFactor: 2, colorScheme: "light" }, all: true },
  { suffix: "-dark", options: { viewport: { width: 1280, height: 860 }, deviceScaleFactor: 2, colorScheme: "dark" }, all: false },
  { suffix: "-phone", options: { viewport: { width: 390, height: 844 }, deviceScaleFactor: 3, isMobile: true, hasTouch: true, colorScheme: "light" }, all: false },
];

function freePort() {
  return new Promise((done) => {
    const server = createServer();
    server.listen(0, "127.0.0.1", () => {
      const { port } = server.address();
      server.close(() => done(port));
    });
  });
}

async function waitFor(url, ms = 15000) {
  const until = Date.now() + ms;
  while (Date.now() < until) {
    try {
      await fetch(url);
      return;
    } catch {
      await new Promise((r) => setTimeout(r, 150));
    }
  }
  throw new Error(`${url} did not answer`);
}

async function capture(browser, server) {
  const port = await freePort();
  const data = mkdtempSync(join(tmpdir(), `${server.name}-shots-`));
  const child = spawn(
    join(root, "target", "release", server.bin),
    ["--demo", "--bind", `127.0.0.1:${port}`, "--web", join(root, server.web), "--data", data],
    { stdio: ["ignore", "ignore", "inherit"] },
  );
  const base = `http://127.0.0.1:${port}`;
  try {
    await waitFor(base);
    // Let the demo settle: some samples make the live charts worth a look.
    await new Promise((r) => setTimeout(r, 20000));
    for (const run of RUNS) {
      const context = await browser.newContext(run.options);
      const setup = await context.request.post(`${base}/api/setup`, { data: { password: PASSWORD } });
      if (!setup.ok()) {
        await context.request.post(`${base}/api/login`, { data: { password: PASSWORD } });
      }
      const page = await context.newPage();
      for (const [file, hash, ready] of run.all ? server.pages : server.pages.slice(0, 1)) {
        await page.goto(`${base}/${hash}`);
        await page.waitForSelector(ready, { timeout: 15000 }).catch(() => {});
        // Springs and charts animate in; wait for them to come to rest.
        await page.waitForTimeout(2500);
        const name = `${server.name}-${file}${run.suffix}.png`;
        await page.screenshot({ path: join(out, name) });
        console.log(`screenshots: ${name}`);
      }
      await context.close();
    }
  } finally {
    child.kill();
    rmSync(data, { recursive: true, force: true });
  }
}

mkdirSync(out, { recursive: true });
const browser = await chromium.launch();
try {
  for (const server of SERVERS) {
    await capture(browser, server);
  }
} finally {
  await browser.close();
}
