#!/usr/bin/env node
// Live view of a 11Browser page: polls the CDP screencast and serves the
// latest frame in a tiny web page (http://127.0.0.1:<view-port>/).
//
//   11browser serve --port 9222
//   node tools/live-view.mjs [--cdp http://127.0.0.1:9222] [--port 9333] [--url <page>] [--target <targetId>] [--frames N]
//
// Needs Node 22+ (global WebSocket and fetch) and a `render` build of 11browser.
// Screencast is poll-on-ack: each ack asks for the next frame, which is only
// sent when the page changed, so the loop re-acks on a timer while idle.
import http from "node:http";

const arg = (name, def) => {
  const i = process.argv.indexOf("--" + name);
  return i > 0 ? process.argv[i + 1] : def;
};
const cdp = arg("cdp", "http://127.0.0.1:9222");
const viewPort = Number(arg("port", "9333"));
const wantTarget = arg("target", undefined);
const maxFrames = Number(arg("frames", "0")); // 0 = run until killed
const token = process.env.CDP_TOKEN;
const headers = token ? { Authorization: `Bearer ${token}` } : {};

const version = await (await fetch(`${cdp}/json/version`, { headers })).json();
const ws = new WebSocket(version.webSocketDebuggerUrl);
await new Promise((res, rej) => { ws.onopen = res; ws.onerror = () => rej(new Error("websocket failed")); });

let nextId = 1;
const pending = new Map();
let frame = null; // base64 PNG
let frames = 0;
let sessionId;

const send = (method, params = {}, session) =>
  new Promise((resolve, reject) => {
    const id = nextId++;
    pending.set(id, { resolve, reject });
    ws.send(JSON.stringify({ id, method, params, ...(session ? { sessionId: session } : {}) }));
  });

ws.onmessage = (ev) => {
  const m = JSON.parse(ev.data);
  if (m.id && pending.has(m.id)) {
    const p = pending.get(m.id);
    pending.delete(m.id);
    if (m.error) p.reject(new Error(m.error.message)); else p.resolve(m.result);
    return;
  }
  if (m.method === "Page.screencastFrame") {
    frame = m.params.data;
    frames += 1;
    send("Page.screencastFrameAck", { sessionId: m.params.sessionId }, sessionId).catch(() => {});
    if (maxFrames && frames >= maxFrames) {
      console.error(`captured ${frames} frames`);
      process.exit(0);
    }
  }
};

// Targets belong to the connection that created them, so another client's
// pages are not visible here: open the page to watch with --url.
const url = arg("url", undefined);
let target;
if (url) {
  const { targetId } = await send("Target.createTarget", { url });
  target = { targetId };
} else {
  const { targetInfos } = await send("Target.getTargets");
  target = targetInfos.find((t) => t.type === "page" && (!wantTarget || t.targetId === wantTarget));
}
if (!target) {
  console.error("no page target on this connection; pass --url <page> to open one");
  process.exit(1);
}
({ sessionId } = await send("Target.attachToTarget", { targetId: target.targetId, flatten: true }));
await send("Page.enable", {}, sessionId);
await send("Page.startScreencast", { format: "png" }, sessionId);
// Idle pages send nothing until they change: poke the loop now and then.
setInterval(() => send("Page.screencastFrameAck", { sessionId: 0 }, sessionId).catch(() => {}), 500);

http
  .createServer((req, res) => {
    if (req.url === "/frame.png") {
      if (!frame) { res.writeHead(204).end(); return; }
      res.writeHead(200, { "Content-Type": "image/png", "Cache-Control": "no-store" });
      res.end(Buffer.from(frame, "base64"));
    } else {
      res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
      res.end(`<!doctype html><title>11Browser live view</title><body style="margin:0;background:#111">
<img id=f src=/frame.png style="max-width:100%"><script>setInterval(()=>{f.src='/frame.png?'+Date.now()},300)</script>`);
    }
  })
  .listen(viewPort, "127.0.0.1", () => console.error(`live view: http://127.0.0.1:${viewPort}/ (target ${target.targetId})`));
