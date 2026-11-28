// Network APIs: Headers, Blob/File/FormData, Request/Response, fetch,
// XMLHttpRequest and document.cookie. All traffic goes through Rust ops
// (eleven-net: SSRF checks, redirects, cookie jar). CORS is not enforced.
(() => {
  "use strict";
  const ops = Deno.core.ops;
  const define = (name, value) =>
    Object.defineProperty(globalThis, name, { value, writable: true, configurable: true });
  const utf8 = new TextEncoder();
  const utf8d = new TextDecoder();

  // ---- Headers --------------------------------------------------------------
  const TOKEN = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;
  const norm = (n) => {
    n = String(n);
    if (!TOKEN.test(n)) throw new TypeError(`invalid header name: ${n}`);
    return n.toLowerCase();
  };
  class Headers {
    #m = new Map();
    constructor(init) {
      if (init instanceof Headers) for (const [k, v] of init) this.append(k, v);
      else if (init && typeof init[Symbol.iterator] === "function") {
        for (const p of init) {
          const a = [...p];
          if (a.length !== 2) throw new TypeError("header pair must have two items");
          this.append(a[0], a[1]);
        }
      } else if (init && typeof init === "object") {
        for (const k of Object.keys(init)) this.append(k, init[k]);
      }
    }
    append(n, v) {
      n = norm(n); v = String(v).trim();
      const cur = this.#m.get(n);
      this.#m.set(n, cur === undefined ? v : `${cur}, ${v}`);
    }
    set(n, v) { this.#m.set(norm(n), String(v).trim()); }
    get(n) { return this.#m.get(norm(n)) ?? null; }
    has(n) { return this.#m.has(norm(n)); }
    delete(n) { this.#m.delete(norm(n)); }
    forEach(cb, t) { for (const [k, v] of this) cb.call(t, v, k, this); }
    getSetCookie() { return []; }
    *entries() { for (const k of [...this.#m.keys()].sort()) yield [k, this.#m.get(k)]; }
    *keys() { for (const [k] of this.entries()) yield k; }
    *values() { for (const [, v] of this.entries()) yield v; }
    [Symbol.iterator]() { return this.entries(); }
  }
  define("Headers", Headers);

  // ---- Blob, File, FormData -------------------------------------------------
  const BYTES = new WeakMap();
  const toBytes = (part) => {
    if (part instanceof Blob) return BYTES.get(part);
    if (part instanceof ArrayBuffer) return new Uint8Array(part.slice(0));
    if (ArrayBuffer.isView(part)) {
      return new Uint8Array(part.buffer.slice(part.byteOffset, part.byteOffset + part.byteLength));
    }
    return utf8.encode(String(part));
  };
  const concat = (chunks) => {
    const out = new Uint8Array(chunks.reduce((n, c) => n + c.length, 0));
    let o = 0;
    for (const c of chunks) { out.set(c, o); o += c.length; }
    return out;
  };
  class Blob {
    #type;
    constructor(parts = [], opts = {}) {
      BYTES.set(this, concat([...parts].map(toBytes)));
      this.#type = opts.type ? String(opts.type).toLowerCase() : "";
    }
    get size() { return BYTES.get(this).length; }
    get type() { return this.#type; }
    async text() { return utf8d.decode(BYTES.get(this)); }
    async arrayBuffer() { return BYTES.get(this).slice().buffer; }
    async bytes() { return BYTES.get(this).slice(); }
    slice(start = 0, end = this.size, type = "") {
      return new Blob([BYTES.get(this).slice(start, end)], { type });
    }
  }
  class File extends Blob {
    constructor(parts, name, opts = {}) {
      super(parts, opts);
      this.name = String(name);
      this.lastModified = opts.lastModified ?? 0;
    }
  }
  class FormData {
    #e = [];
    constructor(form) {
      if (form !== undefined && form !== null && typeof globalThis.__elevenFormEntries === "function") {
        for (const [k, v] of globalThis.__elevenFormEntries(form, null)) this.#e.push([k, v]);
      }
    }
    #entry(name, value, filename) {
      if (value instanceof Blob) {
        const f = value instanceof File && filename === undefined
          ? value : new File([value], filename ?? (value instanceof File ? value.name : "blob"), { type: value.type });
        return [String(name), f];
      }
      return [String(name), String(value)];
    }
    append(n, v, f) { this.#e.push(this.#entry(n, v, f)); }
    set(n, v, f) {
      const e = this.#entry(n, v, f);
      const i = this.#e.findIndex((x) => x[0] === e[0]);
      if (i < 0) this.#e.push(e);
      else { this.#e[i] = e; this.#e = this.#e.filter((x, j) => j <= i || x[0] !== e[0]); }
    }
    get(n) { return this.#e.find((x) => x[0] === String(n))?.[1] ?? null; }
    getAll(n) { return this.#e.filter((x) => x[0] === String(n)).map((x) => x[1]); }
    has(n) { return this.#e.some((x) => x[0] === String(n)); }
    delete(n) { this.#e = this.#e.filter((x) => x[0] !== String(n)); }
    forEach(cb, t) { for (const [k, v] of this) cb.call(t, v, k, this); }
    *entries() { for (const e of this.#e) yield [...e]; }
    *keys() { for (const [k] of this.entries()) yield k; }
    *values() { for (const [, v] of this.entries()) yield v; }
    [Symbol.iterator]() { return this.entries(); }
  }
  define("Blob", Blob);
  define("File", File);
  define("FormData", FormData);

  const multipart = (fd) => {
    const bytes = ops.op_eleven_random(12);
    const boundary = "----11BrowserFormBoundary" + [...bytes].map((b) => b.toString(16).padStart(2, "0")).join("");
    const esc = (s) => s.replace(/\r/g, "%0D").replace(/\n/g, "%0A").replace(/"/g, "%22");
    const chunks = [];
    for (const [name, v] of fd) {
      let head = `--${boundary}\r\nContent-Disposition: form-data; name="${esc(name)}"`;
      if (typeof v === "string") {
        chunks.push(utf8.encode(`${head}\r\n\r\n`), utf8.encode(v), utf8.encode("\r\n"));
      } else {
        head += `; filename="${esc(v.name)}"\r\nContent-Type: ${v.type || "application/octet-stream"}\r\n\r\n`;
        chunks.push(utf8.encode(head), BYTES.get(v), utf8.encode("\r\n"));
      }
    }
    chunks.push(utf8.encode(`--${boundary}--\r\n`));
    return { bytes: concat(chunks), type: `multipart/form-data; boundary=${boundary}` };
  };

  // ---- body mixin -------------------------------------------------------------
  const BODY = new WeakMap();
  const bodyOf = (init) => {
    if (init === null || init === undefined) return null;
    if (typeof init === "string") return { bytes: utf8.encode(init), type: "text/plain;charset=UTF-8" };
    if (init instanceof URLSearchParams) {
      return { bytes: utf8.encode(init.toString()), type: "application/x-www-form-urlencoded;charset=UTF-8" };
    }
    if (init instanceof Blob) return { bytes: BYTES.get(init).slice(), type: init.type };
    if (init instanceof FormData) return multipart(init);
    if (init instanceof ArrayBuffer || ArrayBuffer.isView(init)) return { bytes: toBytes(init), type: "" };
    return { bytes: utf8.encode(String(init)), type: "text/plain;charset=UTF-8" };
  };
  const consume = (o) => {
    const st = BODY.get(o);
    if (st.used) throw new TypeError("body has already been consumed");
    st.used = true;
    return st.bytes ?? new Uint8Array(0);
  };
  const mixin = {
    get bodyUsed() { return BODY.get(this).used; },
    get body() { return null; }, // streams are not implemented
    async text() { return utf8d.decode(consume(this)); },
    async json() { return JSON.parse(utf8d.decode(consume(this))); },
    async arrayBuffer() { return consume(this).slice().buffer; },
    async bytes() { return consume(this).slice(); },
    async blob() { return new Blob([consume(this)], { type: this.headers.get("content-type") ?? "" }); },
    async formData() {
      const type = this.headers.get("content-type") ?? "";
      if (!type.startsWith("application/x-www-form-urlencoded")) {
        throw new TypeError("formData() supports application/x-www-form-urlencoded only");
      }
      const fd = new FormData();
      for (const [k, v] of new URLSearchParams(utf8d.decode(consume(this)))) fd.append(k, v);
      return fd;
    },
  };
  const installBody = (cls) => {
    for (const k of Object.getOwnPropertyNames(mixin)) {
      Object.defineProperty(cls.prototype, k, Object.getOwnPropertyDescriptor(mixin, k));
    }
  };

  // ---- Response -----------------------------------------------------------------
  const REASONS = {
    200: "OK", 201: "Created", 202: "Accepted", 204: "No Content", 206: "Partial Content",
    301: "Moved Permanently", 302: "Found", 303: "See Other", 304: "Not Modified",
    307: "Temporary Redirect", 308: "Permanent Redirect", 400: "Bad Request", 401: "Unauthorized",
    403: "Forbidden", 404: "Not Found", 405: "Method Not Allowed", 409: "Conflict", 410: "Gone",
    418: "I'm a teapot", 422: "Unprocessable Entity", 429: "Too Many Requests",
    500: "Internal Server Error", 502: "Bad Gateway", 503: "Service Unavailable", 504: "Gateway Timeout",
  };
  class Response {
    constructor(body = null, init = {}) {
      const status = init.status === undefined ? 200 : Number(init.status);
      if (!Number.isInteger(status) || status < 200 || status > 599) {
        throw new RangeError(`invalid status: ${init.status}`);
      }
      this.status = status;
      this.statusText = init.statusText === undefined ? (REASONS[status] ?? "") : String(init.statusText);
      this.ok = status >= 200 && status < 300;
      this.headers = new Headers(init.headers);
      this.url = "";
      this.redirected = false;
      this.type = "default";
      const b = bodyOf(body);
      if (b && b.type && !this.headers.has("content-type")) this.headers.set("content-type", b.type);
      BODY.set(this, { bytes: b ? b.bytes : null, used: false });
    }
    clone() {
      if (BODY.get(this).used) throw new TypeError("cannot clone a used response");
      const r = new Response(null, { status: this.status, statusText: this.statusText, headers: this.headers });
      BODY.set(r, { bytes: BODY.get(this).bytes, used: false });
      r.url = this.url; r.redirected = this.redirected; r.type = this.type;
      return r;
    }
    static json(data, init = {}) {
      const h = new Headers(init.headers);
      if (!h.has("content-type")) h.set("content-type", "application/json");
      return new Response(JSON.stringify(data), { ...init, headers: h });
    }
    static error() {
      const r = new Response(null, { status: 200 });
      r.status = 0; r.ok = false; r.type = "error"; r.statusText = "";
      return r;
    }
    static redirect(url, status = 302) {
      return new Response(null, { status, headers: { location: new URL(String(url), location.href).href } });
    }
  }
  installBody(Response);
  define("Response", Response);

  // ---- Request ------------------------------------------------------------------
  const METHODS = ["DELETE", "GET", "HEAD", "OPTIONS", "POST", "PUT", "PATCH"];
  const resolveUrl = (u) => {
    const base = location.href.startsWith("about:") ? undefined : location.href;
    return new URL(String(u), base).href;
  };
  class Request {
    constructor(input, init = {}) {
      const src = input instanceof Request ? input : null;
      this.url = src ? src.url : resolveUrl(input);
      let method = init.method ?? src?.method ?? "GET";
      method = String(method);
      const up = method.toUpperCase();
      this.method = METHODS.includes(up) ? up : method;
      this.headers = new Headers(init.headers ?? src?.headers);
      this.signal = init.signal ?? src?.signal ?? new AbortSignal();
      this.credentials = init.credentials ?? src?.credentials ?? "same-origin";
      this.mode = init.mode ?? src?.mode ?? "cors";
      this.redirect = init.redirect ?? src?.redirect ?? "follow";
      this.cache = init.cache ?? src?.cache ?? "default";
      this.referrer = init.referrer ?? src?.referrer ?? "about:client";
      let b = null;
      if (init.body !== undefined && init.body !== null) b = bodyOf(init.body);
      else if (src && BODY.get(src).bytes) b = { bytes: BODY.get(src).bytes, type: "" };
      if (b && (this.method === "GET" || this.method === "HEAD")) {
        throw new TypeError("Request with GET/HEAD method cannot have body");
      }
      if (b && b.type && !this.headers.has("content-type")) this.headers.set("content-type", b.type);
      BODY.set(this, { bytes: b ? b.bytes : null, used: false });
    }
    clone() {
      if (BODY.get(this).used) throw new TypeError("cannot clone a used request");
      return new Request(this);
    }
  }
  installBody(Request);
  define("Request", Request);

  // ---- fetch --------------------------------------------------------------------
  const withAbort = (p, signal) => new Promise((resolve, reject) => {
    const onAbort = () => reject(signal.reason);
    if (signal.aborted) { onAbort(); return; }
    signal.addEventListener("abort", onAbort, { once: true });
    p.then(
      (v) => { signal.removeEventListener("abort", onAbort); resolve(v); },
      (e) => { signal.removeEventListener("abort", onAbort); reject(e); },
    );
  });

  define("fetch", async (input, init) => {
    const req = new Request(input, init);
    req.signal.throwIfAborted();
    const bytes = BODY.get(req).bytes;
    const head = await withAbort(
      ops.op_eleven_fetch(
        { method: req.method, url: req.url, headers: [...req.headers], hasBody: bytes !== null },
        bytes ?? new Uint8Array(0),
      ),
      req.signal,
    );
    if (req.redirect === "error" && head.redirected) throw new TypeError("fetch: redirect not allowed");
    const body = ops.op_eleven_fetch_body(head.bodyId);
    const headers = new Headers();
    for (const [k, v] of head.headers) {
      if (k !== "set-cookie" && k !== "set-cookie2") headers.append(k, v);
    }
    const res = new Response(body, { status: head.status, headers });
    if (head.status < 200 || head.status > 599) return Response.error();
    res.url = head.url;
    res.redirected = head.redirected;
    res.type = "basic";
    return res;
  });

  // ---- XMLHttpRequest -----------------------------------------------------------
  class XMLHttpRequest extends EventTarget {
    static UNSENT = 0; static OPENED = 1; static HEADERS_RECEIVED = 2; static LOADING = 3; static DONE = 4;
    #method = "GET"; #url = ""; #headers = new Headers(); #res = null; #ctl = null; #timeout = null; #sent = false;
    readyState = 0;
    status = 0;
    statusText = "";
    responseType = "";
    responseURL = "";
    timeout = 0;
    withCredentials = false;
    upload = new EventTarget();
    onreadystatechange = null; onload = null; onerror = null; onabort = null;
    ontimeout = null; onloadend = null; onloadstart = null; onprogress = null;
    #fire(type) {
      const ev = new Event(type);
      const h = this["on" + type];
      if (typeof h === "function") { try { h.call(this, ev); } catch (e) { reportError(e); } }
      this.dispatchEvent(ev);
    }
    #state(n) { this.readyState = n; this.#fire("readystatechange"); }
    open(method, url, async = true) {
      if (async === false) throw new DOMException("synchronous XMLHttpRequest is not supported", "NotSupportedError");
      this.#method = String(method).toUpperCase();
      this.#url = resolveUrl(url);
      this.#headers = new Headers();
      this.#res = null; this.#sent = false;
      this.status = 0; this.statusText = ""; this.responseURL = "";
      this.#state(1);
    }
    setRequestHeader(n, v) {
      if (this.readyState !== 1 || this.#sent) throw new DOMException("invalid state", "InvalidStateError");
      this.#headers.append(n, v);
    }
    getResponseHeader(n) { return this.#res ? this.#res.headers.get(n) : null; }
    getAllResponseHeaders() {
      return this.#res ? [...this.#res.headers].map(([k, v]) => `${k}: ${v}\r\n`).join("") : "";
    }
    overrideMimeType() {}
    get responseText() {
      if (this.responseType !== "" && this.responseType !== "text") {
        throw new DOMException("responseText is only available for text responses", "InvalidStateError");
      }
      return this.#res && this.readyState === 4 ? this.#res.text : "";
    }
    get response() {
      if (!this.#res || this.readyState !== 4) return this.responseType === "" || this.responseType === "text" ? "" : null;
      switch (this.responseType) {
        case "json": try { return JSON.parse(this.#res.text); } catch { return null; }
        case "arraybuffer": return this.#res.bytes.slice().buffer;
        case "blob": return new Blob([this.#res.bytes], { type: this.#res.headers.get("content-type") ?? "" });
        default: return this.#res.text;
      }
    }
    abort() {
      if (this.#ctl) this.#ctl.abort();
    }
    send(body = null) {
      if (this.readyState !== 1 || this.#sent) throw new DOMException("invalid state", "InvalidStateError");
      this.#sent = true;
      this.#ctl = new AbortController();
      const ctl = this.#ctl;
      let timedOut = false;
      let timer = null;
      if (this.timeout > 0) timer = setTimeout(() => { timedOut = true; ctl.abort(); }, this.timeout);
      this.#fire("loadstart");
      fetch(this.#url, {
        method: this.#method,
        headers: this.#headers,
        body: this.#method === "GET" || this.#method === "HEAD" ? undefined : body,
        signal: ctl.signal,
      }).then(async (r) => {
        const bytes = new Uint8Array(await r.arrayBuffer());
        const text = utf8d.decode(bytes);
        this.#res = { headers: r.headers, bytes, text };
        this.status = r.status; this.statusText = r.statusText; this.responseURL = r.url;
        this.#state(2); this.#state(3); this.#state(4);
        this.#fire("load");
      }).catch((e) => {
        this.status = 0;
        this.#state(4);
        if (timedOut) this.#fire("timeout");
        else if (ctl.signal.aborted) this.#fire("abort");
        else { this.#fire("error"); reportErrorQuiet(e); }
      }).finally(() => { if (timer !== null) clearTimeout(timer); this.#fire("loadend"); });
    }
  }
  const reportErrorQuiet = () => {};
  define("XMLHttpRequest", XMLHttpRequest);

  // ---- document.cookie ----------------------------------------------------------
  Object.defineProperty(Document.prototype, "cookie", {
    get() { return ops.op_eleven_cookie_get(location.href); },
    set(v) { ops.op_eleven_cookie_set(location.href, String(v)); },
    configurable: true,
  });
})();
