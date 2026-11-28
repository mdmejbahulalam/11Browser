// Browser API shims layered on the DOM core: console, URL, location, history,
// storage, encoding, crypto, AbortController, navigator, performance.
(() => {
  "use strict";
  const ops = Deno.core.ops;
  const define = (name, value) =>
    Object.defineProperty(globalThis, name, { value, writable: true, configurable: true });

  // ---- DOMException ---------------------------------------------------------
  const CODES = {
    IndexSizeError: 1, HierarchyRequestError: 3, InvalidCharacterError: 5, NotFoundError: 8,
    NotSupportedError: 9, InvalidStateError: 11, SyntaxError: 12, SecurityError: 18,
    QuotaExceededError: 22, DataCloneError: 25, AbortError: 20, TimeoutError: 23,
  };
  class DOMException extends Error {
    constructor(message = "", name = "Error") {
      super(message);
      Object.defineProperty(this, "name", { value: String(name), configurable: true });
      Object.defineProperty(this, "code", { value: CODES[name] ?? 0, configurable: true });
    }
  }
  define("DOMException", DOMException);

  // ---- console (captured for the host) --------------------------------------
  const consoleLog = [];
  const MAX_CONSOLE = 10000;
  const show = (v) => {
    if (typeof v === "string") return v;
    if (v instanceof Error) return v.stack || String(v);
    if (typeof v === "function") return `[Function ${v.name || "anonymous"}]`;
    if (typeof v === "symbol" || typeof v === "bigint" || v === undefined) return String(v);
    try {
      const seen = new WeakSet();
      return JSON.stringify(v, (_k, x) => {
        if (typeof x === "bigint") return String(x);
        if (typeof x === "object" && x !== null) {
          if (seen.has(x)) return "[Circular]";
          seen.add(x);
        }
        return x;
      });
    } catch { return String(v); }
  };
  const format = (args) => {
    if (typeof args[0] !== "string" || !args[0].includes("%")) return args.map(show).join(" ");
    let i = 1;
    const head = args[0].replace(/%([sdifoOjc%])/g, (m, c) => {
      if (c === "%") return "%";
      if (i >= args.length) return m;
      const a = args[i++];
      if (c === "s") return show(a);
      if (c === "d" || c === "i") return String(c === "d" ? Number(a) : parseInt(a, 10));
      if (c === "f") return String(parseFloat(a));
      if (c === "c") return "";
      return show(a);
    });
    return [head, ...args.slice(i).map(show)].join(" ");
  };
  const emit = (level, args) => {
    if (consoleLog.length >= MAX_CONSOLE) consoleLog.shift();
    consoleLog.push({ level, text: format(args) });
  };
  const counts = new Map();
  const timersMap = new Map();
  let groupDepth = 0;
  const con = {};
  for (const level of ["log", "info", "debug", "warn", "error", "trace"]) {
    con[level] = (...a) => emit(level, groupDepth ? [" ".repeat(groupDepth * 2) + format(a)] : a);
  }
  con.assert = (c, ...a) => { if (!c) emit("error", ["Assertion failed:", ...a]); };
  con.dir = (v) => emit("log", [v]);
  con.table = (v) => emit("log", [v]);
  con.group = (...a) => { if (a.length) con.log(...a); groupDepth++; };
  con.groupEnd = () => { groupDepth = Math.max(0, groupDepth - 1); };
  con.count = (l = "default") => { counts.set(l, (counts.get(l) ?? 0) + 1); con.log(`${l}: ${counts.get(l)}`); };
  con.countReset = (l = "default") => { counts.delete(l); };
  con.time = (l = "default") => { timersMap.set(l, __eleven_now()); };
  con.timeEnd = (l = "default") => {
    const t = timersMap.get(l);
    if (t !== undefined) { con.log(`${l}: ${__eleven_now() - t}ms`); timersMap.delete(l); }
  };
  con.timeLog = con.timeEnd;
  define("console", con);
  define("__eleven_take_console", () => consoleLog.splice(0));

  // ---- URLSearchParams / URL ------------------------------------------------
  const enc = (s) =>
    encodeURIComponent(s).replace(/%20/g, "+")
      .replace(/[!'()~]/g, (c) => "%" + c.charCodeAt(0).toString(16).toUpperCase());
  const dec = (s) => {
    const t = s.replace(/\+/g, " ");
    try { return decodeURIComponent(t); } catch { return t; }
  };

  class URLSearchParams {
    #list = [];
    #onChange = null;
    constructor(init = "", onChange = null) {
      this.#onChange = onChange;
      this.#reset(init);
    }
    #reset(init) {
      this.#list = [];
      if (init instanceof URLSearchParams) this.#list = init.#list.map((p) => [...p]);
      else if (typeof init === "string") {
        for (const part of init.replace(/^\?/, "").split("&")) {
          if (!part) continue;
          const i = part.indexOf("=");
          this.#list.push(i < 0 ? [dec(part), ""] : [dec(part.slice(0, i)), dec(part.slice(i + 1))]);
        }
      } else if (init && typeof init[Symbol.iterator] === "function") {
        for (const pair of init) {
          const p = [...pair];
          if (p.length !== 2) throw new TypeError("each pair must have two items");
          this.#list.push([String(p[0]), String(p[1])]);
        }
      } else if (init && typeof init === "object") {
        for (const k of Object.keys(init)) this.#list.push([k, String(init[k])]);
      }
    }
    _replace(s) { this.#reset(s); }
    #changed() { if (this.#onChange) this.#onChange(this.toString()); }
    get size() { return this.#list.length; }
    append(k, v) { this.#list.push([String(k), String(v)]); this.#changed(); }
    delete(k) { k = String(k); this.#list = this.#list.filter((p) => p[0] !== k); this.#changed(); }
    get(k) { return this.#list.find((p) => p[0] === String(k))?.[1] ?? null; }
    getAll(k) { return this.#list.filter((p) => p[0] === String(k)).map((p) => p[1]); }
    has(k) { return this.#list.some((p) => p[0] === String(k)); }
    set(k, v) {
      k = String(k); v = String(v);
      const i = this.#list.findIndex((p) => p[0] === k);
      if (i < 0) this.#list.push([k, v]);
      else {
        this.#list[i][1] = v;
        this.#list = this.#list.filter((p, j) => j <= i || p[0] !== k);
      }
      this.#changed();
    }
    sort() { this.#list.sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0)); this.#changed(); }
    forEach(cb, thisArg) { for (const [k, v] of this.#list) cb.call(thisArg, v, k, this); }
    *entries() { for (const p of this.#list) yield [...p]; }
    *keys() { for (const p of this.#list) yield p[0]; }
    *values() { for (const p of this.#list) yield p[1]; }
    [Symbol.iterator]() { return this.entries(); }
    toString() { return this.#list.map(([k, v]) => `${enc(k)}=${enc(v)}`).join("&"); }
  }
  define("URLSearchParams", URLSearchParams);

  class URL {
    #p;
    #sp;
    constructor(url, base) {
      this.#p = ops.op_eleven_url_parse(String(url), base === undefined ? null : String(base));
      this.#sp = new URLSearchParams(this.#p.search, (s) => this.#apply("search", s));
    }
    static canParse(url, base) {
      try { new URL(url, base); return true; } catch { return false; }
    }
    #apply(field, value) {
      this.#p = ops.op_eleven_url_set(this.#p.href, field, String(value));
      if (field === "search") this.#sp._replace(this.#p.search);
    }
    get href() { return this.#p.href; }
    set href(v) {
      this.#p = ops.op_eleven_url_parse(String(v), null);
      this.#sp._replace(this.#p.search);
    }
    get origin() { return this.#p.origin; }
    get protocol() { return this.#p.protocol; }
    set protocol(v) { this.#apply("protocol", v); }
    get username() { return this.#p.username; }
    set username(v) { this.#apply("username", v); }
    get password() { return this.#p.password; }
    set password(v) { this.#apply("password", v); }
    get hostname() { return this.#p.hostname; }
    set hostname(v) { this.#apply("hostname", v); }
    get port() { return this.#p.port; }
    set port(v) { this.#apply("port", v); }
    get host() { return this.#p.hostname + (this.#p.port ? ":" + this.#p.port : ""); }
    get pathname() { return this.#p.pathname; }
    set pathname(v) { this.#apply("pathname", v); }
    get search() { return this.#p.search; }
    set search(v) { this.#apply("search", v); }
    get hash() { return this.#p.hash; }
    set hash(v) { this.#apply("hash", v); }
    get searchParams() { return this.#sp; }
    toString() { return this.#p.href; }
    toJSON() { return this.#p.href; }
  }
  define("URL", URL);

  // ---- location and history -------------------------------------------------
  let cur = ops.op_eleven_url_parse("about:blank", null);
  const navigations = [];
  let entries = [{ url: cur.href, state: null }];
  let index = 0;
  const parseHref = (u) => ops.op_eleven_url_parse(String(u), cur.href.startsWith("about:") ? null : cur.href);
  const navigate = (href, replace) => {
    const next = parseHref(href);
    const sameDoc = next.href.split("#")[0] === cur.href.split("#")[0] && next.hash !== cur.hash;
    if (sameDoc) {
      const old = cur.href;
      cur = next;
      entries.splice(index + 1, entries.length, { url: cur.href, state: null });
      index = entries.length - 1;
      const ev = new Event("hashchange");
      ev.oldURL = old; ev.newURL = cur.href;
      setTimeout(() => window.dispatchEvent(ev), 0);
    } else {
      navigations.push({ url: next.href, replace: !!replace });
    }
  };
  const loc = {
    get href() { return cur.href; },
    set href(v) { navigate(v, false); },
    get origin() { return cur.origin; },
    get protocol() { return cur.protocol; },
    get host() { return cur.hostname + (cur.port ? ":" + cur.port : ""); },
    get hostname() { return cur.hostname; },
    get port() { return cur.port; },
    get pathname() { return cur.pathname; },
    get search() { return cur.search; },
    get hash() { return cur.hash; },
    assign(u) { navigate(u, false); },
    replace(u) { navigate(u, true); },
    reload() { navigations.push({ url: cur.href, replace: true }); },
    toString() { return cur.href; },
  };
  for (const f of ["protocol", "hostname", "port", "pathname", "search", "hash"]) {
    Object.defineProperty(loc, f, {
      get: Object.getOwnPropertyDescriptor(loc, f).get,
      set(v) { navigate(ops.op_eleven_url_set(cur.href, f, String(v)).href, false); },
      enumerable: true, configurable: true,
    });
  }
  Object.defineProperty(globalThis, "location", {
    get: () => loc,
    set: (v) => navigate(v, false),
    configurable: true,
  });

  const sameOrigin = (a, b) => a.origin === b.origin && a.origin !== "null";
  const moveTo = (i) => {
    index = i;
    cur = ops.op_eleven_url_parse(entries[i].url, null);
    const st = entries[i].state;
    setTimeout(() => {
      const ev = new Event("popstate");
      ev.state = st;
      window.dispatchEvent(ev);
    }, 0);
  };
  const hist = {
    get length() { return entries.length; },
    get state() { return entries[index].state; },
    scrollRestoration: "auto",
    pushState(state, _title, url) {
      const next = url == null ? cur : parseHref(url);
      if (!sameOrigin(next, cur) && cur.href !== "about:blank") {
        throw new DOMException("history URL must be same-origin", "SecurityError");
      }
      const copy = structuredClone(state);
      entries.splice(index + 1, entries.length, { url: next.href, state: copy });
      index = entries.length - 1;
      cur = next;
    },
    replaceState(state, _title, url) {
      const next = url == null ? cur : parseHref(url);
      if (!sameOrigin(next, cur) && cur.href !== "about:blank") {
        throw new DOMException("history URL must be same-origin", "SecurityError");
      }
      entries[index] = { url: next.href, state: structuredClone(state) };
      cur = next;
    },
    go(d = 0) {
      const i = index + Number(d);
      if (d && i >= 0 && i < entries.length) moveTo(i);
    },
    back() { this.go(-1); },
    forward() { this.go(1); },
  };
  define("history", hist);
  define("__eleven_set_location", (href) => {
    cur = ops.op_eleven_url_parse(String(href), null);
    entries = [{ url: cur.href, state: null }];
    index = 0;
    navigations.length = 0;
    sessionData.clear();
  });
  define("__eleven_take_navigation", () => navigations.splice(0));

  // ---- forms and activation ---------------------------------------------------
  // Controls keep `value`/`checked` as script properties; until a script or a
  // tool sets one, the attribute (or default) is the state. Submission records
  // a navigation (GET query or POST body) for the host to perform.
  {
    const E = globalThis.Element.prototype;
    const attr = (el, n) => el.getAttribute(n);
    const ctype = (el) => (attr(el, "type") || (el.localName === "button" ? "submit" : "text")).toLowerCase();
    const formOf = (el) => {
      for (let n = el.parentNode; n; n = n.parentNode) if (n.localName === "form") return n;
      return null;
    };
    const isChecked = (el) => (el.checked !== undefined ? !!el.checked : el.hasAttribute("checked"));
    const isSelected = (o) => (o.selected !== undefined ? !!o.selected : o.hasAttribute("selected"));
    const optValue = (o) => (o.hasAttribute("value") ? attr(o, "value") : o.textContent.replace(/\s+/g, " ").trim());
    const valueOf = (el) => {
      if (el.value !== undefined) return String(el.value);
      if (el.localName === "textarea") return el.textContent;
      const t = ctype(el);
      return attr(el, "value") ?? (t === "checkbox" || t === "radio" ? "on" : "");
    };
    const CONTROLS = "input,select,textarea,button";
    const enc = (s) => encodeURIComponent(s).replace(/%20/g, "+").replace(/[!'()~]/g, (c) => "%" + c.charCodeAt(0).toString(16).toUpperCase());
    const entriesOf = (form, submitter) => {
      const out = [];
      for (const el of form.querySelectorAll(CONTROLS)) {
        if (formOf(el) !== form) continue;
        const name = attr(el, "name");
        if (!name || el.hasAttribute("disabled")) continue;
        const tag = el.localName;
        const ty = tag === "input" ? ctype(el) : "";
        if (tag === "button" || /^(submit|image|button|reset)$/.test(ty)) {
          if (el === submitter) out.push([name, valueOf(el)]);
          continue;
        }
        if (ty === "file") continue;
        if ((ty === "checkbox" || ty === "radio") && !isChecked(el)) continue;
        if (tag === "select") {
          const opts = [...el.querySelectorAll("option")].filter((o) => !o.hasAttribute("disabled"));
          let sel = opts.filter(isSelected);
          if (!sel.length && !el.hasAttribute("multiple") && opts.length) sel = [opts[0]];
          for (const o of sel) out.push([name, optValue(o)]);
          continue;
        }
        out.push([name, valueOf(el).replace(/\r?\n/g, "\r\n")]);
      }
      return out;
    };
    Object.defineProperty(globalThis, "__elevenFormEntries", { value: entriesOf });
    const multipart = (pairs) => {
      const b = "----eleven" + Math.random().toString(16).slice(2);
      let body = "";
      for (const [k, v] of pairs) {
        body += `--${b}\r\nContent-Disposition: form-data; name="${k.replace(/"/g, "%22")}"\r\n\r\n${v}\r\n`;
      }
      return { body: body + `--${b}--\r\n`, contentType: "multipart/form-data; boundary=" + b };
    };
    const doSubmit = (form, submitter) => {
      const pick = (formAttr, own) => (submitter && submitter.hasAttribute(formAttr) ? attr(submitter, formAttr) : attr(form, own));
      const method = (pick("formmethod", "method") || "get").toLowerCase();
      if (method === "dialog") return;
      const action = pick("formaction", "action");
      const next = parseHref(action ? action : cur.href);
      const pairs = entriesOf(form, submitter);
      if (method === "post") {
        const type = (pick("formenctype", "enctype") || "").toLowerCase();
        const { body, contentType } = type === "multipart/form-data"
          ? multipart(pairs)
          : { body: pairs.map(([k, v]) => enc(k) + "=" + enc(v)).join("&"), contentType: "application/x-www-form-urlencoded" };
        navigations.push({ url: next.href, replace: false, method: "POST", body, contentType });
      } else {
        const q = pairs.map(([k, v]) => enc(k) + "=" + enc(v)).join("&");
        navigations.push({ url: ops.op_eleven_url_set(next.href, "search", q).href, replace: false, method: "GET" });
      }
    };
    const submitForm = (form, submitter) => {
      const ev = new Event("submit", { bubbles: true, cancelable: true });
      ev.submitter = submitter ?? null;
      form.dispatchEvent(ev);
      if (!ev.defaultPrevented) doSubmit(form, submitter);
    };
    const onlyForms = (el, fn) => (el.localName === "form" ? fn : undefined);
    Object.defineProperties(E, {
      submit: { configurable: true, get() { const f = this; return onlyForms(f, () => doSubmit(f, null)); } },
      requestSubmit: {
        configurable: true,
        get() { const f = this; return onlyForms(f, (s) => submitForm(f, s ?? null)); },
      },
      elements: {
        configurable: true,
        get() { return this.localName === "form" ? [...this.querySelectorAll(CONTROLS)].filter((c) => formOf(c) === this) : undefined; },
      },
      form: {
        configurable: true,
        get() { return /^(input|select|textarea|button)$/.test(this.localName) ? formOf(this) : undefined; },
      },
    });

    // click(): the event, then the element's activation behavior.
    const activate = (el) => {
      if (el.hasAttribute("disabled")) return;
      const t = el.localName;
      const ty = t === "input" ? ctype(el) : "";
      let undo = null;
      if (ty === "checkbox") {
        const was = isChecked(el);
        el.checked = !was;
        undo = () => { el.checked = was; };
      } else if (ty === "radio" && !isChecked(el)) {
        const scope = formOf(el) || document;
        const group = [...scope.querySelectorAll("input")].filter((r) => ctype(r) === "radio" && attr(r, "name") === attr(el, "name") && formOf(r) === formOf(el));
        const before = group.map((r) => [r, isChecked(r)]);
        for (const r of group) r.checked = false;
        el.checked = true;
        undo = () => { for (const [r, c] of before) r.checked = c; };
      }
      const ev = new Event("click", { bubbles: true, cancelable: true });
      el.dispatchEvent(ev);
      if (ev.defaultPrevented) { if (undo) undo(); return; }
      if (undo) {
        el.dispatchEvent(new Event("input", { bubbles: true }));
        el.dispatchEvent(new Event("change", { bubbles: true }));
      }
      for (let n = el; n && n.nodeType === 1; n = n.parentNode) {
        if (n.localName === "a" && n.hasAttribute("href")) { navigate(attr(n, "href"), false); return; }
        const nt = n.localName === "input" ? ctype(n) : "";
        if (n.localName === "button" || /^(submit|image|reset)$/.test(nt)) {
          const kind = n.localName === "button" ? ctype(n) : nt;
          const form = formOf(n);
          if (form && (kind === "submit" || kind === "image")) submitForm(form, n);
          return;
        }
      }
    };
    Object.defineProperty(E, "click", {
      configurable: true, writable: true,
      value: function click() { activate(this); },
    });
  }

  // ---- storage --------------------------------------------------------------
  const QUOTA = 5_000_000;
  class Storage {
    #m = new Map();
    #size = 0;
    get length() { return this.#m.size; }
    key(i) { return [...this.#m.keys()][i] ?? null; }
    getItem(k) { return this.#m.get(String(k)) ?? null; }
    setItem(k, v) {
      k = String(k); v = String(v);
      const old = this.#m.get(k);
      const next = this.#size - (old === undefined ? 0 : k.length + old.length) + k.length + v.length;
      if (next > QUOTA) throw new DOMException("storage quota exceeded", "QuotaExceededError");
      this.#m.set(k, v);
      this.#size = next;
    }
    removeItem(k) {
      k = String(k);
      const old = this.#m.get(k);
      if (old !== undefined) { this.#size -= k.length + old.length; this.#m.delete(k); }
    }
    clear() { this.#m.clear(); this.#size = 0; }
    _keys() { return [...this.#m.keys()]; }
  }
  const storageProxy = (s) => new Proxy(s, {
    get(t, p) {
      if (typeof p === "string" && !(p in Storage.prototype)) return t.getItem(p) ?? undefined;
      const v = Reflect.get(t, p, t);
      return typeof v === "function" ? v.bind(t) : v;
    },
    set(t, p, v) { if (typeof p === "string") t.setItem(p, v); return true; },
    deleteProperty(t, p) { if (typeof p === "string") t.removeItem(p); return true; },
    has(t, p) { return p in Storage.prototype || (typeof p === "string" && t.getItem(p) !== null); },
    ownKeys(t) { return t._keys(); },
    getOwnPropertyDescriptor(t, p) {
      const v = typeof p === "string" ? t.getItem(p) : null;
      return v === null ? undefined : { value: v, enumerable: true, configurable: true, writable: true };
    },
  });
  const localData = new Storage();
  const sessionData = new Storage();
  const localP = storageProxy(localData);
  const sessionP = storageProxy(sessionData);
  define("Storage", Storage);
  Object.defineProperty(globalThis, "localStorage", { get: () => localP, configurable: true });
  Object.defineProperty(globalThis, "sessionStorage", { get: () => sessionP, configurable: true });

  // ---- encoding -------------------------------------------------------------
  const core = Deno.core;
  class TextEncoder {
    get encoding() { return "utf-8"; }
    encode(s = "") { return core.encode(String(s)); }
    encodeInto(s, dest) {
      let read = 0, written = 0;
      for (const ch of String(s)) {
        const b = core.encode(ch);
        if (written + b.length > dest.length) break;
        dest.set(b, written);
        written += b.length;
        read += ch.length;
      }
      return { read, written };
    }
  }
  class TextDecoder {
    #fatal; #ignoreBOM;
    constructor(label = "utf-8", opts = {}) {
      const l = String(label).trim().toLowerCase();
      if (!["utf-8", "utf8", "unicode-1-1-utf-8"].includes(l)) {
        throw new RangeError(`unsupported encoding: ${label}`);
      }
      this.#fatal = !!opts.fatal;
      this.#ignoreBOM = !!opts.ignoreBOM;
    }
    get encoding() { return "utf-8"; }
    get fatal() { return this.#fatal; }
    get ignoreBOM() { return this.#ignoreBOM; }
    decode(input = new Uint8Array(0)) {
      let u8 = input instanceof ArrayBuffer ? new Uint8Array(input)
        : new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
      if (!this.#ignoreBOM && u8[0] === 0xef && u8[1] === 0xbb && u8[2] === 0xbf) u8 = u8.subarray(3);
      return core.decode(u8);
    }
  }
  define("TextEncoder", TextEncoder);
  define("TextDecoder", TextDecoder);

  const B64 = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  define("btoa", (data) => {
    const s = String(data);
    let out = "";
    for (let i = 0; i < s.length; i += 3) {
      const a = s.charCodeAt(i), b = s.charCodeAt(i + 1), c = s.charCodeAt(i + 2);
      if (a > 255 || b > 255 || c > 255) throw new DOMException("string contains non-Latin1 characters", "InvalidCharacterError");
      const n = (a << 16) | ((b || 0) << 8) | (c || 0);
      out += B64[(n >> 18) & 63] + B64[(n >> 12) & 63]
        + (i + 1 < s.length ? B64[(n >> 6) & 63] : "=") + (i + 2 < s.length ? B64[n & 63] : "=");
    }
    return out;
  });
  define("atob", (data) => {
    const s = String(data).replace(/[\t\n\f\r ]/g, "").replace(/={1,2}$/, "");
    if (s.length % 4 === 1 || /[^A-Za-z0-9+/]/.test(s)) {
      throw new DOMException("invalid base64 string", "InvalidCharacterError");
    }
    let out = "", bits = 0, acc = 0;
    for (const ch of s) {
      acc = (acc << 6) | B64.indexOf(ch);
      bits += 6;
      if (bits >= 8) { bits -= 8; out += String.fromCharCode((acc >> bits) & 255); }
    }
    return out;
  });

  define("structuredClone", (v, o) => core.structuredClone(v, o));

  // ---- crypto ---------------------------------------------------------------
  const INT_ARRAYS = [Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array,
    Int32Array, Uint32Array, BigInt64Array, BigUint64Array];
  define("crypto", {
    getRandomValues(ta) {
      if (!INT_ARRAYS.some((C) => ta instanceof C)) {
        throw new DOMException("argument must be an integer typed array", "TypeMismatchError");
      }
      if (ta.byteLength > 65536) throw new DOMException("too many random bytes requested", "QuotaExceededError");
      new Uint8Array(ta.buffer, ta.byteOffset, ta.byteLength).set(ops.op_eleven_random(ta.byteLength));
      return ta;
    },
    randomUUID() {
      const b = ops.op_eleven_random(16);
      b[6] = (b[6] & 0x0f) | 0x40;
      b[8] = (b[8] & 0x3f) | 0x80;
      const h = [...b].map((x) => x.toString(16).padStart(2, "0"));
      return `${h.slice(0, 4).join("")}-${h.slice(4, 6).join("")}-${h.slice(6, 8).join("")}-${h.slice(8, 10).join("")}-${h.slice(10).join("")}`;
    },
  });

  // ---- AbortController ------------------------------------------------------
  class AbortSignal extends EventTarget {
    aborted = false;
    reason = undefined;
    onabort = null;
    throwIfAborted() { if (this.aborted) throw this.reason; }
    static abort(reason) {
      const s = new AbortSignal();
      s.aborted = true;
      s.reason = reason ?? new DOMException("signal is aborted without reason", "AbortError");
      return s;
    }
    static timeout(ms) {
      const s = new AbortSignal();
      setTimeout(() => abortSignal(s, new DOMException("signal timed out", "TimeoutError")), ms);
      return s;
    }
  }
  const abortSignal = (s, reason) => {
    if (s.aborted) return;
    s.aborted = true;
    s.reason = reason ?? new DOMException("signal is aborted without reason", "AbortError");
    const ev = new Event("abort");
    if (typeof s.onabort === "function") { try { s.onabort(ev); } catch (e) { reportError(e); } }
    s.dispatchEvent(ev);
  };
  class AbortController {
    signal = new AbortSignal();
    abort(reason) { abortSignal(this.signal, reason); }
  }
  define("AbortSignal", AbortSignal);
  define("AbortController", AbortController);

  // ---- navigator, performance ----------------------------------------------
  const nav = {
    userAgent: "Mozilla/5.0 (compatible; 11Browser/0.1)",
    appName: "Netscape",
    platform: "",
    language: "en-US",
    languages: ["en-US", "en"],
    onLine: true,
    cookieEnabled: true,
    hardwareConcurrency: 1,
    webdriver: true,
    get appVersion() { return this.userAgent.replace(/^Mozilla\//, ""); },
  };
  define("navigator", nav);
  define("__eleven_set_user_agent", (ua) => { nav.userAgent = String(ua); });

  // ---- consistent identity (stealth builds call this at page start) ---------
  // Presents one coherent Chrome-like identity and masks `webdriver`. The
  // shims stay ordinary JS objects underneath; see docs for what that means.
  define("__eleven_apply_identity", (json) => {
    const id = JSON.parse(json);
    const lock = (o, k, v) => Object.defineProperty(o, k, { value: v, configurable: true, enumerable: true, writable: false });
    nav.userAgent = id.userAgent;
    for (const k of ["platform", "vendor", "languages", "hardwareConcurrency", "deviceMemory"]) lock(nav, k, id[k]);
    lock(nav, "language", id.languages[0]);
    lock(nav, "webdriver", false);
    lock(nav, "maxTouchPoints", 0);
    lock(nav, "vendorSub", "");
    lock(nav, "productSub", "20030107");
    lock(nav, "appName", "Netscape");
    lock(nav, "pdfViewerEnabled", true);
    const low = { brands: id.brands, mobile: false, platform: id.uaPlatform };
    const high = {
      ...low, architecture: id.architecture, bitness: id.bitness, model: "",
      platformVersion: id.platformVersion, uaFullVersion: id.fullVersionList[0].version,
      fullVersionList: id.fullVersionList, wow64: false,
    };
    const uad = {
      get brands() { return low.brands.map((b) => ({ ...b })); },
      get mobile() { return false; },
      get platform() { return low.platform; },
      getHighEntropyValues(hints) {
        const out = { ...low };
        for (const h of Array.from(hints || [])) if (h in high) out[h] = high[h];
        return Promise.resolve(out);
      },
      toJSON() { return { ...low }; },
    };
    lock(nav, "userAgentData", uad);
    const w = id.screen.width, h = id.screen.height;
    define("screen", {
      width: w, height: h, availWidth: w, availHeight: h - 40, availLeft: 0, availTop: 0,
      colorDepth: 24, pixelDepth: 24, orientation: { type: "landscape-primary", angle: 0 },
    });
    lock(globalThis, "devicePixelRatio", 1);

    // Time zone: one identity, one clock. Date and Intl behave as in UTC so the
    // machine's own zone cannot leak (V8 reads the OS zone; there is no hook).
    {
      const D = Date;
      const P = D.prototype;
      const def = (o, k, v) => Object.defineProperty(o, k, { value: v, writable: true, configurable: true });
      for (const n of ["FullYear", "Month", "Date", "Day", "Hours", "Minutes", "Seconds", "Milliseconds"]) {
        def(P, "get" + n, P["getUTC" + n]);
        if (n !== "Day") def(P, "set" + n, P["setUTC" + n]);
      }
      const NAME = "(Coordinated Universal Time)";
      const parts = (d) => /^(\w+), (\d+) (\w+) (\d+) ([\d:]+) GMT$/.exec(P.toUTCString.call(d));
      def(P, "getTimezoneOffset", function getTimezoneOffset() { return Number.isNaN(this.getTime()) ? NaN : 0; });
      def(P, "toDateString", function toDateString() {
        const m = parts(this);
        return m ? `${m[1]} ${m[3]} ${m[2]} ${m[4]}` : "Invalid Date";
      });
      def(P, "toTimeString", function toTimeString() {
        const m = parts(this);
        return m ? `${m[5]} GMT+0000 ${NAME}` : "Invalid Date";
      });
      def(P, "toString", function toString() {
        const m = parts(this);
        return m ? `${m[1]} ${m[3]} ${m[2]} ${m[4]} ${m[5]} GMT+0000 ${NAME}` : "Invalid Date";
      });
      for (const k of ["toLocaleString", "toLocaleDateString", "toLocaleTimeString"]) {
        const orig = P[k];
        def(P, k, { [k](l, o) { return orig.call(this, l, { timeZone: "UTC", ...(o || {}) }); } }[k]);
      }
      const ZONE = /(GMT|UTC|Z|[+-]\d{2}:?\d{2})\s*(\(.*\))?$/i;
      const asUtc = (s) => {
        if (/^\d{4}-\d\d-\d\dT\d\d:\d\d(:\d\d(\.\d+)?)?$/.test(s)) return s + "Z";
        if (/^\d{4}-\d\d-\d\d$/.test(s) || ZONE.test(s)) return s;
        return s + " GMT";
      };
      const NewDate = function Date(...a) {
        if (!new.target) return P.toString.call(new D());
        if (a.length >= 2) return Reflect.construct(D, [D.UTC(...a)], new.target);
        if (a.length === 1 && typeof a[0] === "string") return Reflect.construct(D, [asUtc(a[0])], new.target);
        return Reflect.construct(D, a, new.target);
      };
      NewDate.prototype = P;
      def(P, "constructor", NewDate);
      def(NewDate, "now", D.now);
      def(NewDate, "UTC", D.UTC);
      def(NewDate, "parse", (s) => D.parse(typeof s === "string" ? asUtc(s) : s));
      def(globalThis, "Date", NewDate);
      const IDF = Intl.DateTimeFormat;
      const NewIDF = function DateTimeFormat(l, o) {
        return Reflect.construct(IDF, [l, { timeZone: "UTC", ...(o || {}) }], new.target || NewIDF);
      };
      NewIDF.prototype = IDF.prototype;
      def(IDF.prototype, "constructor", NewIDF);
      def(NewIDF, "supportedLocalesOf", IDF.supportedLocalesOf);
      def(Intl, "DateTimeFormat", NewIDF);
    }

    // Native-function masking: shims report `[native code]` like built-ins.
    const origToString = Function.prototype.toString;
    const marked = new WeakSet();
    const mark = (f) => { if (typeof f === "function" && !/\[native code\]/.test(origToString.call(f))) marked.add(f); };
    // Breadth-first over property descriptors (getters are never called).
    const seen = new Set([globalThis, nav, uad]);
    const queue = [globalThis, nav, uad];
    while (queue.length && seen.size < 20000) {
      const o = queue.pop();
      const next = [];
      let keys = [];
      try { keys = Reflect.ownKeys(o); } catch (e) { continue; }
      for (const k of keys) {
        let d;
        try { d = Object.getOwnPropertyDescriptor(o, k); } catch (e) { continue; }
        if (!d) continue;
        next.push(d.value, d.get, d.set);
      }
      try { next.push(Object.getPrototypeOf(o)); } catch (e) {}
      for (const v of next) {
        if (typeof v === "function") mark(v);
        if (v && (typeof v === "object" || typeof v === "function") && !seen.has(v)) {
          seen.add(v);
          queue.push(v);
        }
      }
    }
    const toString = function toString() {
      if (marked.has(this)) return `function ${this.name || ""}() { [native code] }`;
      return origToString.call(this);
    };
    marked.add(toString);
    Object.defineProperty(Function.prototype, "toString", { value: toString, writable: true, configurable: true });
  });

  const origin = Date.now();
  define("performance", {
    timeOrigin: origin,
    now: () => __eleven_now(),
    mark: (name) => ({ name, entryType: "mark", startTime: __eleven_now(), duration: 0 }),
    measure: (name) => ({ name, entryType: "measure", startTime: 0, duration: __eleven_now() }),
    getEntriesByName: () => [],
    getEntriesByType: () => [],
    clearMarks() {}, clearMeasures() {},
  });

  // ---- getComputedStyle -------------------------------------------------------
  // A script-level cascade: UA display defaults, <style> rules (specificity,
  // order, !important), the style attribute, and inheritance for the usual
  // inherited properties. No @media, var(), pseudo-classes, or linked sheets.
  {
    const BLOCK = new Set("address article aside blockquote body dd details dialog div dl dt fieldset figcaption figure footer form h1 h2 h3 h4 h5 h6 header hgroup hr html legend main nav ol p pre section summary ul".split(" "));
    const NONE = new Set("head link meta script style title template area base datalist noscript param source track".split(" "));
    const INHERITED = ["color", "font-family", "font-size", "font-style", "font-weight", "line-height", "text-align", "visibility", "cursor", "white-space"];
    const NAMED = {
      black: "0, 0, 0", white: "255, 255, 255", red: "255, 0, 0", green: "0, 128, 0", blue: "0, 0, 255",
      yellow: "255, 255, 0", orange: "255, 165, 0", purple: "128, 0, 128", gray: "128, 128, 128", grey: "128, 128, 128",
    };
    const color = (v) => {
      const t = v.trim().toLowerCase();
      if (NAMED[t]) return `rgb(${NAMED[t]})`;
      let m = /^#([0-9a-f]{3})$/.exec(t);
      if (m) return `rgb(${[...m[1]].map((c) => parseInt(c + c, 16)).join(", ")})`;
      m = /^#([0-9a-f]{6})$/.exec(t);
      if (m) return `rgb(${[0, 2, 4].map((i) => parseInt(m[1].slice(i, i + 2), 16)).join(", ")})`;
      return v.trim();
    };
    const norm = (prop, v) => (/color$/.test(prop) ? color(v) : v.trim());
    const specificity = (sel) => {
      const s = sel.replace(/\[[^\]]*\]/g, " .a ");
      const ids = (s.match(/#[\w-]+/g) || []).length;
      const cls = (s.match(/\.[\w-]+|:[\w-]+(?!:)/g) || []).length;
      const tags = (s.replace(/#[\w-]+|\.[\w-]+|:+[\w-]+(\([^)]*\))?/g, " ").match(/(^|[\s>+~])[a-zA-Z][\w-]*/g) || []).length;
      return ids * 10000 + cls * 100 + tags;
    };
    const parseDecls = (text) => {
      const out = [];
      for (const part of text.split(";")) {
        const i = part.indexOf(":");
        if (i < 0) continue;
        const prop = part.slice(0, i).trim().toLowerCase();
        let val = part.slice(i + 1).trim();
        const imp = /!\s*important\s*$/i.test(val);
        val = val.replace(/!\s*important\s*$/i, "").trim();
        if (prop && val) out.push({ prop, val, imp });
      }
      return out;
    };
    let ruleCache = null;
    let ruleKey = "";
    const rules = () => {
      const styles = [...document.querySelectorAll("style")];
      const key = styles.map((s) => s.textContent).join("\u0000");
      if (ruleCache && key === ruleKey) return ruleCache;
      const list = [];
      let order = 0;
      for (const css of styles.map((s) => s.textContent)) {
        const text = css.replace(/\/\*[\s\S]*?\*\//g, "");
        const re = /([^{}@]+)\{([^{}]*)\}/g;
        let m;
        while ((m = re.exec(text))) {
          const decls = parseDecls(m[2]);
          for (const sel of m[1].split(",")) {
            const s = sel.trim();
            if (s) list.push({ sel: s, spec: specificity(s), order: order++, decls });
          }
        }
      }
      ruleKey = key;
      return (ruleCache = list);
    };
    const own = (el) => {
      const won = new Map(); // prop -> {val, imp, spec, order}
      const offer = (prop, val, imp, spec, order) => {
        const cur = won.get(prop);
        const better = !cur || (imp && !cur.imp) ||
          (imp === cur.imp && (spec > cur.spec || (spec === cur.spec && order >= cur.order)));
        if (better) won.set(prop, { val, imp, spec, order });
      };
      for (const r of rules()) {
        let hit = false;
        try { hit = el.matches(r.sel); } catch { hit = false; }
        if (hit) for (const d of r.decls) offer(d.prop, d.val, d.imp, r.spec, r.order);
      }
      for (const d of parseDecls(el.getAttribute("style") || "")) offer(d.prop, d.val, d.imp, 1e6, 1e9);
      return won;
    };
    const compute = (el) => {
      const result = new Map();
      const parent = el.parentNode && el.parentNode.nodeType === 1 ? compute(el.parentNode) : null;
      const mine = own(el);
      for (const p of INHERITED) {
        if (mine.has(p) && mine.get(p).val !== "inherit") result.set(p, norm(p, mine.get(p).val));
        else if (parent && parent.has(p)) result.set(p, parent.get(p));
      }
      for (const [p, o] of mine) {
        if (!result.has(p)) result.set(p, o.val === "inherit" && parent ? parent.get(p) ?? "" : norm(p, o.val));
      }
      if (!mine.has("display")) {
        const t = el.localName;
        result.set("display", NONE.has(t) ? "none" : BLOCK.has(t) ? "block" : t === "li" ? "list-item" : "inline");
      }
      if (!result.has("color")) result.set("color", "rgb(0, 0, 0)");
      if (!result.has("visibility")) result.set("visibility", "visible");
      if (!result.has("font-size")) result.set("font-size", "16px");
      return result;
    };
    const camel = (k) => k.replace(/-([a-z])/g, (_m, c) => c.toUpperCase());
    const kebab = (k) => k.replace(/[A-Z]/g, (c) => "-" + c.toLowerCase());
    define("getComputedStyle", (el) => {
      if (!el || el.nodeType !== 1) throw new TypeError("getComputedStyle: argument is not an Element");
      const m = compute(el);
      const api = {
        getPropertyValue: (p) => m.get(String(p).toLowerCase()) ?? "",
        getPropertyPriority: () => "",
        item: (i) => [...m.keys()][i] ?? "",
        get length() { return m.size; },
        get cssText() { return [...m].map(([k, v]) => `${k}: ${v};`).join(" "); },
      };
      return new Proxy(api, {
        get: (t, k) => (k in t ? t[k] : typeof k === "string" ? m.get(kebab(k)) ?? "" : undefined),
        has: (t, k) => k in t || (typeof k === "string" && m.has(kebab(k))),
        ownKeys: () => [...m.keys()].map(camel),
        getOwnPropertyDescriptor: (t, k) => (typeof k === "string" && m.has(kebab(k))
          ? { value: m.get(kebab(k)), enumerable: true, configurable: true } : undefined),
      });
    });
  }

  // ---- document additions ---------------------------------------------------
  let readyState = "loading";
  Object.defineProperties(Document.prototype, {
    location: { get: () => loc, configurable: true },
    defaultView: { get: () => globalThis, configurable: true },
    URL: { get: () => cur.href, configurable: true },
    documentURI: { get: () => cur.href, configurable: true },
    baseURI: { get: () => cur.href, configurable: true },
    referrer: { get: () => "", configurable: true },
    readyState: { get: () => readyState, configurable: true },
    characterSet: { get: () => "UTF-8", configurable: true },
  });
  define("__eleven_set_ready_state", (s) => { readyState = String(s); });
})();
