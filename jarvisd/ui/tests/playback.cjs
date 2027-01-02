// После npm run build:panel, с установленным Playwright:
// node jarvisd/ui/tests/playback.cjs (CHROMIUM_PATH — необязательный путь к браузеру).
const assert = require("node:assert/strict");
const { readFile } = require("node:fs/promises");
const { createServer } = require("node:http");
const { once } = require("node:events");
const { join } = require("node:path");
const { setTimeout: wait } = require("node:timers/promises");
const { chromium } = require("playwright");

const build = join(__dirname, "../../../build/ui/panel");
const clients = new Set();
const reads = [];
const errors = [];
let connections = 0;
let rev = 1;
let volume = 45;
let measured;
let available = true;
let journals = 0;
let seeks = 0;

function track(ID, source = "yandex-music") {
  return {
    source, source_name: source === "yandex-music" ? "Яндекс Музыка" : "Jellyfin",
    track: { ID, Title: "Трек " + ID, Author: "Исполнитель" },
    playing: true, paused: false, loading: false, pos: 60, dur: 180, queue_rev: 0,
  };
}
let music = track("1");
function send(type, id = ++rev) {
  const data = JSON.stringify({ v: 1, rev: id, music, volume_pct: volume });
  for (const res of clients) res.write(`event: ${type}\ndata: ${data}\n\n`);
}

const server = createServer(async (req, res) => {
  const path = new URL(req.url, "http://localhost").pathname;
  const json = data => res.writeHead(200, { "Content-Type": "application/json" }).end(JSON.stringify(data));
  if (path === "/api/events") {
    if (!available) return res.writeHead(404).end();
    res.writeHead(200, { "Content-Type": "text/event-stream", "Cache-Control": "no-store" });
    clients.add(res);
    connections++;
    res.on("close", () => clients.delete(res));
    rev = 1;
    return send("snapshot", rev);
  }
  if (path === "/api/state") return json({ settings: { onboarded: true }, speaker: { volume_pct: 10 }, panel: {}, keys: {} });
  if (path === "/api/journal") {
    journals++;
    return json({ mic: true, volume_pct: measured ?? volume });
  }
  if (path === "/api/music") {
    if (req.method === "POST") {
      let body = "";
      for await (const chunk of req) body += chunk;
      const command = JSON.parse(body);
      if (command.action === "seek") {
        seeks++;
        const old = { ...music, pos: command.sec };
        music = { ...music, pos: 25, paused: true };
        send("position_changed");
        await wait(300);
        return json(old);
      }
    } else reads.push(performance.now());
    const reply = { ...music, cover: "/art/" + music.track.ID };
    if (music.track.ID === "3") await wait(500);
    return json(reply);
  }
  if (path === "/api/speaker/volume") {
    await wait(500);
    return json({ volume: 2, percent: 20 });
  }
  if (path.startsWith("/api/")) return json({});
  if (path.startsWith("/art/")) {
    if (path === "/art/2") await wait(700);
    return res.writeHead(200, { "Content-Type": "image/svg+xml" })
      .end('<svg xmlns="http://www.w3.org/2000/svg" width="300" height="300"><rect width="300" height="300" fill="green"/></svg>');
  }
  const asset = path.startsWith("/_app/") ? path : "/index.html";
  const type = asset.endsWith(".js") ? "text/javascript" : asset.endsWith(".css") ? "text/css" : "text/html";
  try { res.writeHead(200, { "Content-Type": type }).end(await readFile(join(build, asset))); }
  catch { res.end(); }
});

async function run() {
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const origin = "http://127.0.0.1:" + server.address().port;
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH,
    args: ["--mute-audio", "--disable-background-networking", "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1"] });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 920 } });
    page.setDefaultTimeout(5000);
    page.on("pageerror", e => { errors.push(e.message); console.error(e.message); });
    await page.route("**/*", route => route.request().url().startsWith(origin + "/") ? route.continue() : route.abort());
    await page.goto(origin, { waitUntil: "domcontentloaded" });
    const check = (selector, value) => page.waitForFunction(([selector, value]) => {
      const node = document.querySelector(selector);
      return node && (node.dataset.v ?? node.textContent) === value;
    }, [selector, value]);
    const level = percent => page.waitForFunction(p => document.querySelector("#vol-big")?.textContent === p + "%", percent);
    for (const prefix of ["np", "pl"]) {
      const card = prefix === "np" ? "#np" : "#plh";
      const title = "#" + prefix + "-title";
      const clock = "#" + prefix + "-cur";
      const art = card + " img.ok";
      await check(title, "Трек 1");
      await page.waitForSelector(art, { state: "attached" });
      assert.equal(connections, 1);
      const start = performance.now();
      music = { ...track("2", "jellyfin-music"), pos: 0 };
      send("source_changed");
      await check(title, "Трек 2");
      await check(clock, "0:00");
      assert.equal(await page.locator(art).count(), 0);
      console.log(prefix, "смена трека и сброс часов, мс", Math.round(performance.now() - start));
      const pause = performance.now();
      music.paused = true;
      send("playback_changed");
      await page.waitForSelector(card + '[data-state="paused"]', { state: "attached" });
      console.log(prefix, "пауза, мс", Math.round(performance.now() - pause));
      const changeVolume = performance.now();
      volume = 65;
      send("volume_changed");
      await level(65);
      console.log(prefix, "громкость, мс", Math.round(performance.now() - changeVolume));
      const seek = performance.now();
      music.pos = 45;
      send("position_changed");
      await check(clock, "0:45");
      console.log(prefix, "перемотка, мс", Math.round(performance.now() - seek));
      music = track("3");
      send("track_changed");
      await check(title, "Трек 3");
      music = { ...track("4"), paused: true, pos: 9 };
      volume = 70;
      send("playback_changed");
      await check(title, "Трек 4");
      await check(clock, "0:09");
      await level(70);
      await wait(800);
      assert.equal(await page.locator(art).count(), 2);
      assert.deepEqual(await page.locator(art).evaluateAll(nodes => nodes.map(n => n.getAttribute("src"))), ["/art/4", "/art/4"]);
      assert.equal(await page.locator(card).getAttribute("data-state"), "paused");
      const drag = async label => {
        const rect = await page.locator(card + ' [aria-label="' + label + '"][role=slider]').boundingBox();
        await page.mouse.move(rect.x + rect.width * 0.3, rect.y + rect.height / 2);
        await page.mouse.down();
        await page.mouse.move(rect.x + rect.width * 0.6, rect.y + rect.height / 2);
        await wait(60);
      };
      const before = seeks;
      await drag("Перемотка");
      await page.mouse.up();
      await check(clock, "0:25");
      await wait(400);
      assert.equal(await page.locator(clock).getAttribute("data-v"), "0:25");
      assert.equal(seeks, before + 1);
      await drag("Перемотка");
      const held = await page.locator(clock).getAttribute("data-v");
      music.pos = 11;
      send("position_changed");
      await wait(60);
      assert.equal(await page.locator(clock).getAttribute("data-v"), held);
      music = track("1");
      send("track_changed");
      await check(title, "Трек 1");
      await page.mouse.up();
      await drag("Громкость колонки");
      volume = 5;
      send("volume_changed");
      await wait(60);
      assert.notEqual(await page.locator("#vol-big").textContent(), "5%");
      await page.mouse.up();
      volume = 45;
      send("volume_changed");
      await level(45);
      await wait(1100);
      await level(45);
      assert.equal(seeks, before + 1);
      if (prefix === "np") await page.locator("#np-cover").click();
    }
    // Алиса изменила уровень сама. Поток продолжает передавать события трека.
    measured = 55;
    await level(55);
    send("position_changed");
    await wait(100);
    await level(55);
    measured = undefined;
    volume = 30;
    send("volume_changed");
    await level(30);
    assert.ok(journals >= 2);
    available = false;
    music = track("5");
    reads.length = 0;
    for (const res of clients) res.end();
    await check("#pl-title", "Трек 5");
    await wait(2150);
    assert.ok(reads.length >= 2 && reads[1] - reads[0] > 1800);
    console.log("HTTP, интервал в мс", Math.round(reads[1] - reads[0]));
    available = true;
    music = track("6");
    await page.evaluate(() => window.dispatchEvent(new Event("online")));
    await check("#pl-title", "Трек 6");
    assert.equal(connections, 2);
    await page.locator("#logout").click();
    await page.locator("#gate-pass").fill("fixture");
    assert.equal(clients.size, 0);
    await page.locator("#gate-btn").click();
    await check("#pl-title", "Трек 6");
    assert.equal(connections, 3);
    assert.deepEqual(errors, []);
    console.log("Оба плеера, HTTP, восстановление и повторный вход прошли проверку");
  } finally { await browser.close(); }
}

run().catch(error => { console.error(error); process.exitCode = 1; }).finally(() => {
  server.close();
  server.closeAllConnections();
});
