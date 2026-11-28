// Drives a real puppeteer-core against `11browser serve`. Run:
//   node compat.mjs <path-to-11browser.exe>
import { spawn } from "node:child_process";
import http from "node:http";
import assert from "node:assert/strict";
import puppeteer from "puppeteer-core";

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
let serverLog = "";
const ws = await new Promise((resolve, reject) => {
  let buf = "";
  const t = setTimeout(() => reject(new Error("server did not start: " + buf)), 15000);
  child.stderr.on("data", (d) => {
    serverLog += d;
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
  try {
    let timer;
    const limit = new Promise((_, rej) => {
      timer = setTimeout(() => rej(new Error("step timed out after 15s")), 15000);
    });
    try {
      await Promise.race([fn(), limit]);
    } finally {
      clearTimeout(timer);
    }
    results.push([name, "ok"]);
    console.log("  ok  ", name);
  } catch (e) {
    const msg = "FAIL: " + String(e.stack || e).split("\n").slice(0, 2).join(" | ").slice(0, 300);
    results.push([name, msg]);
    console.log("  FAIL", name, msg);
  }
}

let browser;
try {
  browser = await puppeteer.connect({ browserWSEndpoint: ws, protocolTimeout: 8000 });
  let page;
  await step("newPage", async () => {
    page = await browser.newPage();
  });
  await step("goto", async () => {
    const r = await page.goto(base + "/", { waitUntil: "load" });
    assert.equal(r.status(), 200);
  });
  await step("title", async () => assert.equal(await page.title(), "Home"));
  await step("evaluate", async () => assert.equal(await page.evaluate(() => 1 + 2), 3));
  await step("evaluate dom", async () =>
    assert.equal(await page.evaluate(() => document.getElementById("h").textContent), "hello"));
  await step("content", async () => assert.match(await page.content(), /hello/));
  await step("$ and textContent", async () => {
    const h = await page.$("#h");
    assert.ok(h);
    assert.equal(await h.evaluate((e) => e.textContent), "hello");
  });
  await step("$$", async () => assert.equal((await page.$$("h1, input")).length, 2));
  await step("click", async () => {
    await page.click("#b");
    assert.equal(await page.evaluate(() => window.clicked), 1);
  });
  await step("type", async () => {
    await page.type("#i", "abc");
    assert.equal(await page.evaluate(() => document.getElementById("i").value), "abc");
  });
  await step("console event", async () => {
    const p2 = await browser.newPage();
    const got = new Promise((r) => p2.on("console", (m) => r(m.text())));
    await p2.goto(base + "/");
    assert.match(await got, /from page/);
  });
  await step("cookies", async () =>
    assert.equal((await page.cookies()).find((c) => c.name === "sid")?.value, "1"));
  await step("setCookie", async () => {
    await page.setCookie({ name: "k", value: "v", url: base });
    assert.ok((await page.cookies()).some((c) => c.name === "k"));
  });
  await step("request interception", async () => {
    await page.setRequestInterception(true);
    page.once("request", (r) =>
      r.respond({ status: 200, contentType: "text/html", body: "<h1 id=m>mocked</h1>" }));
    await page.goto(base + "/", { waitUntil: "load" });
    assert.equal(await page.evaluate(() => document.getElementById("m").textContent), "mocked");
    await page.setRequestInterception(false);
  });
  await step("close page", async () => {
    await page.close();
  });
  await step("version", async () => assert.match(await browser.version(), /11Browser|Chrome/));
} catch (e) {
  results.push(["connect", "FAIL: " + String(e.stack || e).split("\n").slice(0, 4).join(" | ")]);
} finally {
  try {
    await browser?.disconnect();
  } catch {}
  child.kill();
  web.close();
}
const serverErrors = [...new Set(serverLog.split("\n").filter((l) => l.startsWith("cdp error")))];
if (serverErrors.length) console.log("server-side CDP errors:\n" + serverErrors.join("\n"));
let failed = 0;
for (const [n, r] of results) {
  console.log(r === "ok" ? "PASS" : "FAIL", n, r === "ok" ? "" : r);
  if (r !== "ok") failed++;
}
console.log(`${results.length - failed}/${results.length} passed`);
process.exit(failed ? 1 : 0);
