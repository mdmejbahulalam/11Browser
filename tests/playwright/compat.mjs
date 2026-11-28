// Drives real playwright-core (connectOverCDP) against `11browser serve`.
//   node compat.mjs <path-to-11browser.exe>
import { spawn } from "node:child_process";
import http from "node:http";
import assert from "node:assert/strict";
import { chromium } from "playwright-core";

const exe = process.argv[2];
if (!exe) throw new Error("usage: node compat.mjs <11browser.exe>");

const web = http.createServer((req, res) => {
  if (req.url === "/") {
    res.setHeader("content-type", "text/html");
    res.setHeader("set-cookie", "sid=1; Path=/");
    res.end(`<title>Home</title><h1 id="h">hello</h1>
      <input id="i"><button id="b" onclick="window.clicked=(window.clicked||0)+1">go</button>
      <script>console.log("from page", 42)</script>`);
  } else {
    res.statusCode = 404;
    res.end("nope");
  }
});
await new Promise((r) => web.listen(0, "127.0.0.1", r));
const base = `http://127.0.0.1:${web.address().port}`;

const child = spawn(exe, ["--allow-private-network", "serve", "--port", "0"], {
  stdio: ["ignore", "ignore", "pipe"],
});
const ws = await new Promise((resolve, reject) => {
  let buf = "";
  const t = setTimeout(() => reject(new Error("server did not start: " + buf)), 15000);
  child.stderr.on("data", (d) => {
    buf += d;
    const m = /(ws:\/\/\S+)/.exec(buf);
    if (m) {
      clearTimeout(t);
      resolve(m[1]);
    }
  });
});

const results = [];
async function step(name, fn) {
  let timer;
  try {
    const limit = new Promise((_, rej) => {
      timer = setTimeout(() => rej(new Error("step timed out after 15s")), 15000);
    });
    await Promise.race([fn(), limit]);
    results.push([name, "ok"]);
    console.log("  ok  ", name);
  } catch (e) {
    const msg = "FAIL: " + String(e.stack || e).split("\n").slice(0, 2).join(" | ").slice(0, 300);
    results.push([name, msg]);
    console.log("  FAIL", name, msg);
  } finally {
    clearTimeout(timer);
  }
}

let browser;
try {
  await step("connectOverCDP", async () => {
    browser = await chromium.connectOverCDP(ws, { timeout: 10000 });
  });
  let ctx, page;
  await step("newContext/newPage", async () => {
    ctx = browser.contexts()[0] ?? (await browser.newContext());
    page = await ctx.newPage();
  });
  await step("goto", async () => {
    const r = await page.goto(base + "/", { waitUntil: "load" });
    assert.equal(r.status(), 200);
  });
  await step("title", async () => assert.equal(await page.title(), "Home"));
  await step("evaluate", async () => assert.equal(await page.evaluate(() => 1 + 2), 3));
  await step("content", async () => assert.match(await page.content(), /hello/));
  await step("locator text", async () =>
    assert.equal(await page.locator("#h").textContent(), "hello"));
  await step("click", async () => {
    await page.click("#b");
    assert.equal(await page.evaluate(() => window.clicked), 1);
  });
  await step("fill", async () => {
    await page.fill("#i", "abc");
    assert.equal(await page.evaluate(() => document.getElementById("i").value), "abc");
  });
  await step("console event", async () => {
    const p2 = await ctx.newPage();
    const got = new Promise((r) => p2.on("console", (m) => r(m.text())));
    await p2.goto(base + "/");
    assert.match(await got, /from page/);
  });
  await step("cookies", async () =>
    assert.equal((await ctx.cookies()).find((c) => c.name === "sid")?.value, "1"));
  await step("route fulfill", async () => {
    await page.route("**/*", (r) =>
      r.fulfill({ status: 200, contentType: "text/html", body: "<h1 id=m>mocked</h1>" }));
    await page.goto(base + "/", { waitUntil: "load" });
    assert.equal(await page.evaluate(() => document.getElementById("m").textContent), "mocked");
    await page.unroute("**/*");
  });
  await step("close page", async () => {
    await page.close();
  });
  await step("version", async () => assert.ok(browser.version().length > 0));
} catch (e) {
  results.push(["connect", "FAIL: " + String(e.stack || e).split("\n").slice(0, 4).join(" | ")]);
} finally {
  try {
    await browser?.close();
  } catch {}
  child.kill();
  web.close();
}
let failed = results.filter(([, r]) => r !== "ok").length;
console.log(`${results.length - failed}/${results.length} passed`);
process.exit(failed ? 1 : 0);
